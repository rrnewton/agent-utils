#!/usr/bin/env python3
"""Command-line control of persistent coding-agent sessions."""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import sys
import textwrap
from collections.abc import Mapping, Sequence
from importlib.resources import files
from pathlib import Path
from typing import NamedTuple

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from agentctl import __version__, registry_layout, sender_header
from agentctl.agent import QueueResult, _shown_error
from agentctl.client import HerdrClient
from agentctl.errors import (
    AgentPending, AgentPossiblySubmitted, HerdrRunError, resend_decision, safe_to_retry, still_queued,
)
from agentctl.legacy_cli import _ascii_float, _bounded_uint, keep_slot_teardown
from agentctl.profiles import (
    AGENTCLOUD_HARNESS,
    configuration_root, effort_levels, load_configuration, load_profiles,
    permission_bypass_flag, probe_muse_model,
    validate_raw_harness_arguments,
)
from agentctl.killpid import SIGNALS as _KILL_SIGNALS
from agentctl.sessions import Sessions
from agentctl.skill_install import install_skill
from agentctl.stop_recovery import StopRecoveryParser, stop_refusal_message
from agentctl.subagents import environment_entries, redact_token_values


def guide(document: str) -> int:
    """Print documentation embedded in the installed package, offline."""
    sys.stdout.write(files("agentctl").joinpath(document).read_text(encoding="utf-8"))
    return 0


def resolve_registry(
    registry: str, *, cwd: Path | None = None, environ: Mapping[str, str] | None = None,
    home: Path | None = None,
) -> str:
    """Resolve the registry every command uses (#1169 slot-registry-discovery).

    One precedence: an explicit ``--registry`` other than the bare unset
    spelling wins; then ``AGENTCTL_REGISTRY`` when set and nonempty; then,
    for the unset default ``.agentctl``, the nearest ``.agentctl`` in the
    working directory's ancestors; with no registry in any ancestor the
    default stands, exactly as before discovery existed. The walk is
    lexical — it never consults mounts or the Git worktree a directory
    belongs to — so it crosses a wrkslots slot's bind mount and worktree
    boundaries and reaches the harness registry above it. A Git-root lookup
    could not: a slot is its own worktree, so its toplevel is the slot itself.
    A deleted working directory decides nothing: explicit and environment
    registries answer, and the bare default stands (#3049).

    The walk stops before the user's home directory: ``~/.agentctl`` is the
    plugin home (the ``AGENTCTL_HOME`` default), never a project registry,
    so a command anywhere under home, or a nearer link to the plugin home,
    must not silently join it. Comparison is by physical identity, so a
    trailing slash, a symlink or a bind-mount spelling of ``HOME`` still
    stops the walk. With no home to stop at (``HOME`` unset or empty) only
    the working directory itself is checked, rather than walking to the
    filesystem root and picking up a stray ``/.agentctl``. A nearer
    ``.agentctl`` that is a file or cannot be inspected does not stop this
    infallible walk, and ``./.agentctl`` names this directory's own.
    """
    if registry != ".agentctl":
        return registry
    environment = os.environ if environ is None else environ
    override = environment.get("AGENTCTL_REGISTRY")
    if override:
        return override
    if cwd is None:
        try:
            start = Path.cwd()
        except OSError:
            return registry
    else:
        start = cwd
    stop = home
    if stop is None:
        named = environment.get("HOME")
        stop = Path(named) if named else None
    stop_key = Sessions._bridge_path_key(stop) if stop is not None else None
    plugin = Sessions._bridge_path_key(stop / ".agentctl") if stop is not None else None
    for depth, directory in enumerate((start, *start.parents)):
        if stop_key is None:
            if depth > 0:
                break
        elif Sessions._bridge_path_key(directory) == stop_key:
            break
        candidate = directory / ".agentctl"
        if candidate.is_dir() and Sessions._bridge_path_key(candidate) != plugin:
            return str(candidate)
    return registry


def _common(parser: argparse.ArgumentParser, *, inherited: bool = False) -> None:
    default: object = argparse.SUPPRESS if inherited else ".agentctl"
    parser.add_argument("--registry", "--state", default=default, metavar="DIR",
        help="private session registry; default: $AGENTCTL_REGISTRY when set and nonempty, else the nearest "
             ".agentctl in the working directory's ancestors, else .agentctl (so a command run inside a "
             "wrkslots slot finds the harness registry above it)")
    parser.add_argument("--herdr-bin", default=argparse.SUPPRESS if inherited else "herdr", metavar="PATH",
        help="Herdr executable for interactive control (default: installed herdr)")
    parser.add_argument("--show-tokens", action="store_true",
        default=argparse.SUPPRESS if inherited else False,
        help="print exact record token values instead of their sha256:<12 hex> markers (debugging only)")


def _shown(result: object, args: argparse.Namespace) -> object:
    """A result as printed: token markers by default, exact with --show-tokens."""
    return result if getattr(args, "show_tokens", False) else redact_token_values(result)


#: The core reads that take --json, each of them declaring the flag itself.
#: It isn't a global, because a global would also have to mean something on
#: every command that prints text or serves a protocol. The other edition
#: has a few more of these; the ones here are the reads both editions share,
#: the receipt under `adv delivery` included.
_JSON_COMMANDS = frozenset(("capabilities", "profiles", "list", "status", "doctor", "read", "receipt"))


def _json_argument(parser: argparse.ArgumentParser, document: str) -> None:
    parser.add_argument("--json", action="store_true",
        help=f"print {document} as one versioned JSON document, and print a runtime failure as an "
             "agentctl-error/v1 document on stdout beside the usual message on stderr "
             "(default: the output this command has always printed)")


def _json_requested(args: argparse.Namespace) -> bool:
    return getattr(args, "command", None) in _JSON_COMMANDS and bool(getattr(args, "json", False))


def _print_json_error(args: argparse.Namespace, message: str, exit_code: int) -> None:
    """Print one runtime failure as the JSON a --json caller asked for.

    The caller still gets the same message on stderr and the same exit
    code, so asking for JSON adds the document without hiding the words a
    person at a terminal needs. A document that exits nonzero on its own
    terms -- an unclean doctor report, a list with an unreadable row, a
    receipt answered by outcome -- never reaches here, because those
    commands return their code rather than raise.
    """
    try:
        print(json.dumps(_shown({
            "schema": "agentctl-error/v1", "command": args.command,
            "error": message, "exit_code": exit_code,
        }, args), indent=2, sort_keys=True))
    except BrokenPipeError:
        pass  # the pipe went away under the document; stderr still answers
    print(f"agentctl: {message}", file=sys.stderr)


def _drain_exit(result: QueueResult) -> int:
    """A drain's exit, in the ranking both editions share (#3091).

    An unknown queue state outranks a quarantine, a quarantine
    outranks a remainder, and a drain that only set prompts aside
    untyped isn't a success. Reading ``blocked`` first hid exactly
    the filing a caller most needs to see: a teaching quarantined at
    its attempt bound, with the work behind it still held, exited 75
    here and 76 in Rust over byte-identical documents (owner 358).
    This edition's own paths never name an unknown prompt, since it
    runs no wrapper, but the ranking still answers for one.
    """
    if result.unknown:
        return 1
    if result.quarantined:
        return 76
    if result.blocked is not None:
        return 75
    if result.cancelled and not result.delivered:
        return 65
    return 0


#: How the top level groups the commands it still lists. Names and
#: headings only: every summary but ``adv``'s comes from the parser, so
#: the listing can't drift from the help a command prints for itself.
#: ``adv`` isn't a parser subcommand at all -- the prescan below
#: canonicalises it -- so its line stands beside the table. The headings
#: and their order match the other edition's, over the commands this one
#: registers. A test holds this table, the ``adv`` table and the chat
#: split against the parsers exactly, which is what keeps the next
#: command from landing in no tier.
_HELP_GROUPS: tuple[tuple[str, tuple[str, ...]], ...] = (
    ("Work with an agent", (
        "start", "send", "replace", "stop", "attach", "adopt", "revive", "restart",
        "drain", "pause", "resume",
    )),
    ("Look at what's happening", (
        "list", "status", "read", "wait", "doctor", "tree", "capabilities",
    )),
    ("Coordinate", (
        "chat", "hold", "profiles", "coordinator", "manage", "delegate", "manager",
        "park", "unpark", "org",
        "purpose", "set", "progress",
    )),
    ("Names and harnesses", (
        "rename", "alias", "move", "goal", "set-effort", "set-model",
        "attach-self", "skill", "mcp",
    )),
    ("Learn more", ("orientation", "quickstart", "userguide", "adv")),
)

_ADV_SUMMARY = (
    "Advanced commands in five groups: delivery, session, ops, recovery "
    "and chat administration."
)


class _AdvGroup(NamedTuple):
    name: str
    heading: str
    summary: str
    #: Every name the group routes, in table order -- the order an
    #: ambiguous prefix lists its candidates in.
    commands: tuple[str, ...]
    #: The routable names this edition doesn't register. Canonicalising
    #: one feeds the refusal by name in main(), so it refuses under
    #: ``adv`` exactly as it does at the top; a listing never promises it.
    refused: tuple[str, ...] = ()


#: The one tier table (#3351 agentctl-cli-slice2). The prescan, the
#: ``adv`` listings, prefix matching, the hidden-alias notes and the
#: chat help filter all read it, so none of them can disagree about
#: where a verb lives. This edition isn't a mirror of the other one, so
#: the table is shorter: it moves only what these parsers register,
#: plus the four names refused by name without registering (``idle``,
#: the fifth, stays at the top), and the names this edition doesn't
#: know at all gain nothing. ``chat`` routes to the chat parser's own
#: verbs; every other group routes to top-level commands.
_ADV_GROUPS: tuple[_AdvGroup, ...] = (
    _AdvGroup(
        "delivery", "Delivery evidence",
        "Delivery evidence: where a sent prompt ended, and the questions blocking one.",
        ("receipt", "prompts", "answer", "pacing"),
        ("pacing",),
    ),
    _AdvGroup(
        "session", "Naming internals",
        "Naming internals: the pins and bindings behind an agent's recorded identity.",
        ("anchor", "promote", "bind-session", "bind-profile"),
    ),
    _AdvGroup(
        "ops", "Operations",
        "Operations: watchers, units, redaction, and process and registry maintenance.",
        ("watch", "watch-agents", "tabs", "services", "install-units", "redact",
         "kill-pid", "migrate", "migrate-layout"),
        ("tabs", "services"),
    ),
    _AdvGroup(
        "recovery", "Recovery",
        "Recovery: bringing teams and headless workers back.",
        ("restore", "restore-teams", "team", "reset", "repair"),
        ("team",),
    ),
    _AdvGroup(
        "chat", "Chat administration",
        "Chat administration: the bridge's own lifecycle, beside the reply loop "
        "under 'agentctl chat'.",
        ("launch", "init", "tick", "run", "deregister"),
    ),
)

_HELP_WIDTH = 100
_HELP_SUMMARY_LIMIT = 160


def _help_summary(text: str) -> str:
    """A command's one-line summary: its help's first sentence, capped.

    Several first sentences run to a paragraph, and a listing that printed
    them whole wouldn't be one anybody scans. The command's own help keeps
    every word.
    """
    collapsed = " ".join(text.split())
    sentence = collapsed
    for match in re.finditer(r"[.!?](?:\))?(?=\s|$)", collapsed):
        if match.start() and collapsed[match.start() - 1] == ".":
            continue  # an ellipsis, as in NAME..., doesn't end the sentence
        sentence = collapsed[:match.end()]
        break
    if len(sentence) <= _HELP_SUMMARY_LIMIT:
        return sentence
    return sentence[:_HELP_SUMMARY_LIMIT - 3].rsplit(" ", 1)[0].rstrip(" ,;:(--") + "..."


def _help_entry(label: str, text: str) -> str:
    prefix = f"  {label:<20}"
    return "\n".join(textwrap.wrap(
        text, width=_HELP_WIDTH, initial_indent=prefix,
        subsequent_indent=" " * len(prefix),
        break_long_words=False, break_on_hyphens=False,
    ))


def _command_summaries(root: argparse.ArgumentParser) -> dict[str, str]:
    """Each registered command's one-line summary, from the parser itself."""
    commands = next(
        action for action in root._actions
        if isinstance(action, argparse._SubParsersAction)
    )
    return {
        choice.dest: _help_summary(choice.help or "")
        for choice in commands._choices_actions
        if choice.help != argparse.SUPPRESS
    }


class _AgentctlParser(StopRecoveryParser):
    """The root parser, whose help groups the commands it actually parses.

    argparse can't group subparsers, so the root renders its own top level
    from its subparser action and from _HELP_GROUPS. This class is also the
    class of every child, because argparse defaults parser_class to type
    (self), so the grouping keys off an explicit root marker that only the
    parser parser() builds carries. A child's help is argparse's, unchanged.
    """

    _agentctl_root = False

    def _stop_registry(self, registry: str) -> str:
        # `-C` already ran, so this is the real entry point's resolution
        # from the directory the command runs in: an explicit spelling,
        # then the environment, then the upward walk. Joining the bare
        # default onto the working directory would name a `.agentctl`
        # discovery never chose, and the recovery promises an exact
        # command or none at all.
        return resolve_registry(registry)

    def format_help(self) -> str:
        if not self._agentctl_root:
            return super().format_help()
        summaries = {**_command_summaries(self), "adv": _ADV_SUMMARY}
        options = {
            action.dest: action for action in self._actions if action.option_strings
        }
        lines = [
            f"usage: {self.prog} [-h] [-C DIR]... [--version] [COMMAND ...]",
            "",
            *textwrap.wrap(self.description or "", width=_HELP_WIDTH),
        ]
        for heading, names in _HELP_GROUPS:
            lines += ["", f"{heading}:"]
            lines += [_help_entry(name, summaries[name]) for name in names]
        lines += ["", "Options:"]
        for dest in ("chdir", "help", "version"):
            action = options[dest]
            label = ", ".join(action.option_strings)
            if isinstance(action.metavar, str):
                label += f" {action.metavar}"
            lines.append(_help_entry(label, " ".join((action.help or "").split())))
        lines += ["", *textwrap.wrap(
            "--registry and the other options every command shares are documented in each "
            "command's help (agentctl list --help, for example), and they work before or "
            "after the command -- before 'adv' or after the full command, for an advanced "
            "one. Without --registry or $AGENTCTL_REGISTRY, agentctl looks "
            "for .agentctl in the working directory and each directory above it, stopping "
            "before your home directory, so a command inside a project finds that "
            "project's registry.",
            width=_HELP_WIDTH,
        )]
        if self.epilog:
            lines += ["", self.epilog]
        return "\n".join(lines) + "\n"


def _message(parser: argparse.ArgumentParser) -> None:
    group = parser.add_mutually_exclusive_group()
    group.add_argument("text", nargs="?", metavar="TEXT", help="literal instruction text; quote spaces and shell characters")
    group.add_argument("--file", metavar="PATH", help="read the instruction from a UTF-8 file")


def _delivery(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--deadline", type=_ascii_float, default=600.0, metavar="SECONDS",
        help="interactive only: limit for the waits before typing in a send or drain; the clock starts before the first lifecycle lock but doesn't bound that wait or a later attempt's, and this edition doesn't read send_deadline_seconds; a managed send or drain holds no lock between attempts, and each attempt gets what's left for a held delivery or pane lock beside a zero-length readiness probe. Each lock wait attempts before it checks and the drain doesn't stop at its loop head, so free locks and an idle pane's zero-length readiness probe can still type past a deadline that has already passed. A refusal isn't pending by promise, either: the set-aside reading asks first, so a tombstone, a cancelled copy or an already-read deadline settles the prompt, and a permanent block can file ordinary work at its settled-pass bound, where busyness stays pending. A prompt already being typed is finished and committed first (default: 600 seconds)")
    parser.add_argument("--ready-timeout", type=_ascii_float, default=900.0, metavar="SECONDS",
        help="interactive only: maximum readiness wait; 0 leaves busy work queued (default: 900 seconds)")
    parser.add_argument("--working-timeout", type=_ascii_float, default=30.0, metavar="SECONDS",
        help="interactive only: wait for evidence that input was accepted (default: 30 seconds)")
    parser.add_argument("--max-attempts", type=_bounded_uint, default=3, metavar="COUNT",
        help="interactive only: delivery attempt limit; a pane drain files any prompt whose attempts reach a call bound of at least 3, ordinary prompts included, and work behind an ordinary filing goes on while a filed barrier keeps holding its queue; a smaller per-call budget keeps the prompt pending and stops that drain, with the result saying pending rather than delivered; the count is judged again on the document reloaded after readiness, so a copy arriving during the wait can't bypass it, and uncertain input is never replayed automatically (default: 3)")
    parser.add_argument("--deliver-while-working", action="store_true",
        help="interactive only: also type into a Claude Code pane that is working, native or behind a root slot "
             "relay, and let Claude Code queue the prompt behind its turn (default: off, which waits for idle or "
             "done). The composer must be empty first and the submission verified; a prompt Claude Code never "
             "accepts is taken back out and stays pending. Codex ordinary follow-ups use Enter while working "
             "by default; slash commands and unsupported harnesses still wait")


def _u64(value: str) -> int:
    if not value or not value.isascii() or not value.isdigit():
        raise argparse.ArgumentTypeError("expected an ASCII unsigned integer")
    parsed = int(value, 10)
    if parsed > (1 << 64) - 1:
        raise argparse.ArgumentTypeError("value must fit in an unsigned 64-bit integer")
    return parsed


def _environment_entry(value: str) -> str:
    try:
        return environment_entries((value,))[0]
    except HerdrRunError as exc:
        raise argparse.ArgumentTypeError(str(exc)) from exc


def parser() -> argparse.ArgumentParser:
    """Build real subcommands with operation-specific options and examples."""
    root = _AgentctlParser(prog="agentctl", allow_abbrev=False,
        description="Start persistent coding agents, delegate follow-up work, and keep their terminals accessible.",
        epilog=("Start here: agentctl quickstart\n"
            "Examples:\n"
            "  agentctl start reviewer --cwd . --brief 'Review the current changes'\n"
            "  agentctl adopt reviewer --pane w1:p2 --workspace project --cwd /work/project --harness codex"),
        formatter_class=argparse.RawDescriptionHelpFormatter)
    root._agentctl_root = True
    # Top level only, never in _common: -C changes which registry every
    # later relative path reaches, so it stays in the one position a
    # reader of the command line can see before the command, the way the
    # other edition keeps it out of its globals. main() takes it out of
    # the prefix and changes directory before anything resolves a path;
    # it's declared here so the help names it and a misplaced one is an
    # ordinary usage error.
    root.add_argument("-C", "--chdir", action="append", default=[], metavar="DIR",
        help="change to DIR before running the command, as git -C does; repeatable, with each "
             "DIR taken from the one before it, so registry discovery and every relative path "
             "start there. Only before the command, and a DIR that can't be entered is named "
             "with exit 2, before --help, --version or a parse error about some later word; a word "
             "the prefix scan can't place ahead of it (an unknown option, a value that's missing, "
             "a --, or a combined short like -hC) leaves the whole line to the parser, which may "
             "answer first there (default: the working directory)")
    _common(root)
    root.add_argument("--version", action="version", version=f"agentctl {__version__}")
    root.add_argument("--userguide", action="store_true", help="print the complete installed guide and exit")
    commands = root.add_subparsers(dest="command", metavar="COMMAND")

    def command(name: str, purpose: str, example: str, *, named: bool = False) -> argparse.ArgumentParser:
        child = commands.add_parser(name, help=purpose, description=purpose, allow_abbrev=False,
            epilog=f"Example: {example}", formatter_class=argparse.RawDescriptionHelpFormatter)
        root.share_stop_context(child)
        _common(child, inherited=True)
        if named:
            child.add_argument("name", metavar="NAME", help="registered session name (lowercase letters, digits, hyphens)")
        return child

    start = command("start", "Start a named interactive agent or a resumable headless worker.",
        "agentctl start reviewer --harness codex --cwd . --brief 'Review this change'", named=True)
    start.add_argument("--cwd", default=".", metavar="DIR", help="worker working directory (default: current directory)")
    start.add_argument("--profile", metavar="NAME",
        help="owner-configured profile from CWD/.agentctl/profiles.json, or, when CWD has none, from the "
             "profiles.json beside a registry named .agentctl (so a worktree outside the project "
             "uses the project's profiles); accepts --resume for local interactive Claude/Codex/Muse profiles; conflicts "
             "with other explicit harness launch settings. The top-level required_env key of profiles.json names, per "
             "harness, variables that must be present and nonempty at launch (a profile's own required_env list adds "
             "more); any launch missing one is refused, naming the variable and a profile that sets it")
    start.add_argument("--mode", choices=("interactive", "headless"), default=None,
        help="interactive keeps a native TUI; headless runs this edition's turn-runner (adapter=turn-runner) over resumable structured turns, not the Rust harness-wrapper whose Claude/Codex/Muse/Pi/Antigravity records this edition can't run (default: interactive)")
    start.add_argument("--backend", choices=("herdr", "tmux"), default="herdr",
        help="terminal host; interactive requires Herdr (default: herdr)")
    start.add_argument("--harness", default=None, metavar="KIND",
        help="native harness: codex/claude/muse interactive, codex/agy/muse headless turn-runner; headless Codex/agy/Muse here aren't the Rust wrapper's lanes (default: codex)")
    start.add_argument("--model", metavar="MODEL", help="native model name; omission preserves the harness default")
    start.add_argument("--reasoning-effort", "--effort", dest="reasoning_effort", metavar="EFFORT",
        help="structured harness effort (alias: --effort); use the profile or this option, never a duplicate raw argument")
    start.add_argument("--masked-paths", action="append", default=[], metavar="PATH",
        help="owner-declared off-limits path to mask; repeatable. Only the Rust edition of agentctl "
             "launches masked agents; this edition refuses rather than launching unmasked")
    start.add_argument("--resume", metavar="SESSION",
        help="resume an explicit native conversation for local interactive Claude/Codex/Muse, optionally using --profile")
    start.add_argument("--harness-arg", action="append", default=[], metavar="ARG",
        help="literal interactive harness argument; repeat and use = for flags")
    start.add_argument("--env", action="append", default=[], type=_environment_entry,
        metavar="KEY=VALUE",
        help="interactive Herdr only: set a literal variable in the created tab; repeat; values are not shown by status. "
             "A PATH set here is reordered by the pane shell's startup files; give a team tool directory with the "
             "top-level launch_env key of profiles.json instead, which every interactive start and revive types into "
             "the pane after those files have run")
    start.add_argument("--workspace-id", metavar="ID",
        help="interactive only: exact Herdr workspace; default: configured project workspace, else HERDR_WORKSPACE_ID, else shared subagents; an explicit ID must match configured policy")
    start.add_argument("--purpose", metavar="TEXT",
        help="one-line description of what the agent is for, recorded at start and shown by status and !who "
             "(default: the slot's recorded purpose, else the brief's first line)")
    first = start.add_mutually_exclusive_group()
    first.add_argument("--brief", metavar="TEXT", help="initial task, submitted after launch")
    first.add_argument("--file", metavar="PATH", help="UTF-8 file containing the initial task")
    start.add_argument("--slot", metavar="SLOT",
        help="interactive only in this edition (a headless slot is the Rust edition's, #3328): box the agent to this wrkslots agent slot (plain-worktree, image-backed, or Eden); "
             "the pane shell is replaced by the line `wrkslots shell-command SLOT` prints (per-slot "
             "slice limits and, except with cgroup isolation, a confined file-system view) before "
             "the harness starts, and the agent's cwd is the slot directory, or an Eden slot's mount "
             "(its alias with --slot-checkout-alias). Wrkslots supplies the slot type from its record, "
             "and a validate slot refuses by name with the routes that stand, because a lane bound to "
             "one couldn't finish its lifecycle. Root isolation refuses an Eden slot, and a "
             "missing or dead mount refuses before a record or a tab. Needs a wrkslots "
             "executable: AGENTCTL_WRKSLOTS_BIN, profiles.json \"wrkslots\", or wrkslots on PATH; "
             "agentctl settles the path from where the command stands, after any -C, because the "
             "manager itself runs in the project directory")
    start.add_argument("--slot-isolation", choices=("userns", "cgroup", "root"), default=None,
        help="with --slot: userns = limits plus the file-system view in a user namespace; root = the "
             "same view built through sudo -n, for harness launchers that need a setuid step (claude, "
             "codex and muse only, and never an Eden slot: the boxed harness runs behind sudo's terminal relay, so agentctl launches "
             "it itself, reads its state from Herdr's screen rules, and types prompts with screen "
             "verification; goals are unavailable); cgroup = limits only, with the host's own view, "
             "which is what an Eden slot's Sapling store work needs (default: the project's "
             "configuration.sandbox.isolation, else userns)")
    start.add_argument("--slot-project", metavar="DIR",
        help="with --slot: wrkslots project root (default: --cwd, searched upward for .wrkslots.yml)")
    start.add_argument("--slot-checkout-alias", metavar="DIR",
        help="with --slot on an Eden slot: bind its checkout at this existing empty host directory inside the box, and work there (userns only; cgroup has no file-system view and works at the mount, and a /tmp alias isn't supported for a lane). Recorded, so revive, restart and restore replay it")
    start.add_argument("--startup-timeout", type=_ascii_float, default=30.0, metavar="SECONDS",
        help="interactive startup deadline, greater than 0 and at most 300 (default: 30)")
    start.add_argument("--takes-reports", metavar="A,B,C",
        help="Rust edition only; this edition refuses it by name (exit 2): start a sub-coordinator "
             "taking at least two counted live effective direct reports of the new agent's effective "
             "manager, "
             "comma-separated, judged on the tree after the move with both managers at or below "
             "direct_report_cap (default 8 in REGISTRY/settings.json, 0 turns the cap off); after a "
             "successful start the subset moves and one roster brief queues to the new agent; it "
             "requires --file, whose content identifies the roster message, and a "
             "launch failure moves nothing (default: no reports are taken and the plain cap applies)")
    _delivery(start)
    start.epilog = (start.epilog or "") + (
        "\n\nOrientation: a fresh conversation with a brief gets a short orientation once, above "
        "the brief, naming the agent, who it answers to, the verdict words it may claim, and how "
        "to message other agents (`agentctl orientation` renders that template from the registry's current settings, so it won't reproduce what a lane taught earlier received). A resumed "
        "conversation and a start with no brief get nothing, later sends never repeat it, and a "
        "single-line slash brief such as /goal travels bare with the orientation ordered after it "
        "as its own message; both queue before either drains, so a brief left pending keeps its "
        "teaching beside it. An interactive start checks the exact text that will queue against "
        "the 120 KiB typed limit before the record exists, a resumed brief included; that limit "
        "is new in this edition, and its turn-runner has none, since numbered turns go to its "
        "runner rather than a pane. A whitespace-only brief refuses either way. The verdict words are "
        "done_markers in REGISTRY/settings.json (1 to 16 markers of 1 to 64 bytes each, no "
        "duplicates, no leading or trailing whitespace, no control, direction, line-separator, default-ignorable or interlinear-annotation character, and no "
        "first character the verdict parsers strip (whitespace, *, _, # or a reply bullet); with "
        "exactly two the order is finished, then blocked; absent is DONE: and BLOCKED:, and a "
        "present but unusable value is the default whole with a warning)."
        "\n\nDirect-report cap: direct_report_cap in REGISTRY/settings.json bounds one manager's live "
        "(running or starting) effective direct reports (a JSON integer from 0 to 1000000; default 8 "
        "when absent or null, 0 turns the cap off, and an unusable value warns and uses 8). A warning "
        "prints at 6 or more effective direct reports, whatever enabled cap is set. Counting reads the "
        "role-effective tree this edition derives from the recorded fields: a live lane counts against "
        "its role-effective parent when its in-registry edge resolves (cycle cuts included), when a "
        "deliberate-unowned marker stands, or when its park's review has passed, while an unexpired park "
        "spends no span and lanes that were already free-floating, stale-token and other-registry lanes "
        "included, count for nobody (#3103). A nominal, finished, parked, departing, declined or revoked "
        "manager relieves nobody's span, so its reports roll up to the nearest manager who is real, and a "
        "malformed departure marker stops the cap until an operator removes it, cap off included. The agent "
        "a start creates counts once for its own check, a real sub-coordinator's reports do not count at the root, and stopped, "
        "stopping, launch-failed, and unreadable records count nowhere (unreadable ones are named). "
        "This edition records no manager edge, so its start always counts at the designated coordinator and stamps the deliberate-unowned marker before the first save, which keeps the lane counting in every later check; it "
        "can refuse where a Rust start under a sub-coordinator would allow; with no designated "
        "coordinator there is nobody to cap. A start over the cap refuses with exit 1 before any pane, "
        "record, slot claim, or brief, naming the manager and reports, parking and retiring finished "
        "reports first, and printing the split that fits (#3129): one Rust start that creates a sub-coordinator taking a fitted counted subset "
        "(--managed-by MANAGER --file BRIEF_FILE --takes-reports A,B, with SUB, DIR, an existing "
        "PROFILE and the brief to choose), the same subset delegated to an existing live "
        "sub-coordinator with room, then a stop command; where no single start can fit both "
        "managers it says so, the warning at 6 carries the same split, and both name widening an "
        "existing matching lane instead (set-effort LANE ultra for Muse or Codex, no Claude Code "
        "ultracode switch yet, then one bundled brief for its internal subagents or dynamic "
        "workflows). A success also warns when at least three live tree children hang under "
        "the coordinator without counting (#3129), named whole, with the Rust "
        "`agentctl coordinator repair-reports` audit and --apply commands where some name "
        "this coordinator and registry with a stale token, because the cap will not refuse "
        "for that load. There is no per-start "
        "bypass. Retire a report, delegate a subset with the Rust "
        "`agentctl delegate --to SUB NAME... --brief-file PATH [--dry-run]`, start the exit with the "
        "Rust --takes-reports A,B,C, record a manager with the Rust `agentctl manage NAME --by MANAGER`, "
        "or deliberately change the setting. Adopt warns instead of refusing; restore, revive, rename, "
        "stop, and promote are exempt.")

    adopt = command("adopt", "Register an existing Herdr agent without taking ownership of its runtime; Muse requires a pinned foreground process. Adopt never refuses for the direct-report cap (direct_report_cap in REGISTRY/settings.json, default 8, 0 off): on success it warns at 6 or more live effective direct reports under the designated coordinator, and also when it leaves that manager over a smaller cap or with at least three live tree children the cap does not count (#3129).",
        "agentctl --registry /work/project/.agentctl adopt reviewer --pane w1:p2 --workspace project --cwd /work/project --harness codex")
    adopt.add_argument("name", metavar="NAME",
        help="new local registry name you choose for this agent (lowercase letters, digits, hyphens); not a Herdr name, and an already-registered name is refused")
    adopt.add_argument("--pane", required=True, metavar="ID",
        help="exact live Herdr pane containing the agent: the pane_id from `herdr pane list`, never a tab ID or title (required)")
    adopt.add_argument("--workspace", required=True, metavar="LABEL",
        help="expected live Herdr workspace label, as `herdr workspace get WORKSPACE_ID` reports it, not the workspace ID; a mismatch is refused (required)")
    adopt.add_argument("--cwd", required=True, metavar="DIR",
        help="expected live agent working directory, as `herdr pane get PANE_ID` reports it; compared canonically (required)")
    adopt.add_argument("--harness", required=True, metavar="KIND",
        help="expected live harness kind (the agent `herdr pane get PANE_ID` reports), for example codex, claude, or muse (required)")
    adopt.add_argument("--session", metavar="ID",
        help="optional stable native conversation ID already reported by this exact pane")
    adopt.add_argument("--profile", metavar="NAME",
        help="launch profile to attach at adoption: the profile must exist and name the adopted harness kind, or adoption is refused. `bind-profile` attaches one later instead")
    adopt.epilog = (
        "Discover the assertions first, with read-only Herdr commands:\n\n"
        "  herdr pane list\n"
        "  herdr pane get w1:p2\n"
        "  herdr workspace get w1\n\n"
        "`pane list` names every pane with its tab and workspace IDs. A tab can hold\n"
        "several panes, so pick the exact pane running the agent: --pane takes that\n"
        "pane_id, never a tab_id, tab title, or label. `pane get` on it reports the\n"
        "workspace_id, cwd, agent (the --harness kind), and native session if any.\n"
        "Give that workspace_id (w1 here) to `herdr workspace get`, which reports the\n"
        "workspace label (project here): --workspace takes the label, not the ID.\n"
        "NAME is a new local registry name you choose; adoption renames nothing in\n"
        "Herdr, so the pane, tab, workspace, agent, and process keep their names.\n"
        "When you name a registry, pass the same --registry to adopt and to every\n"
        "later agentctl command for NAME (status, send, drain, goal, stop); the\n"
        "Herdr discovery commands take no registry.\n\n"
        + (adopt.epilog or "")
    )

    command("move", "Move a running owned native Herdr agent into an existing workspace required by project configuration; adopted, custom-pane, and multi-pane tabs are refused.",
        "agentctl move reviewer", named=True)

    rename = command("rename", "Rename a running native or adopted agent: registry entry, Herdr agent name, and tab label "
        "together. Use it when an agent's warm context is still useful but its purpose changed; prefer a new agent "
        "otherwise. An interrupted rename refuses both names until the same command is rerun.",
        "agentctl rename reviewer release-reviewer", named=True)
    rename.add_argument("new_name", metavar="NEW", help="new registered name (lowercase letters, digits, hyphens)")
    rename.add_argument("--keep-alias", metavar="DURATION", default=None,
        help="keep the old name as an alias of the new one for this long (for example 14d, 48h, 30m); "
             "without it the old name stops resolving at once; it does not waive the chat-binding refusal")
    rename_bindings = rename.add_mutually_exclusive_group()
    rename_bindings.add_argument("--move-bindings", action="store_true",
        help="carry the agent's active chat bindings to the new name, queueing an "
             "[agentctl chat bridge] notice in each thread for the bridge to post (default: "
             "refuse the rename while any active binding exists in a scanned bridge)")
    rename_bindings.add_argument("--end-bindings", action="store_true",
        help="end the agent's active chat bindings with the rename, queueing an "
             "[agentctl chat bridge] notice "
             "in each thread for the bridge to post (default: refuse the rename while any active "
             "binding exists in a scanned bridge)")
    rename.add_argument("--bridge-state", action="append", default=[], metavar="DIR",
        help="a bridge state directory to scan for bindings, in addition to the bridges registered "
             "for discovery (repeatable; default: discovered bridges only, with bridges the scan "
             "could not check reported as unchecked)")
    rename.epilog = (rename.epilog or "") + (
        "\n  agentctl rename reviewer release-reviewer --keep-alias 14d\n"
        "  agentctl rename reviewer release-reviewer --move-bindings\n"
        "  agentctl rename reviewer release-reviewer --end-bindings --bridge-state DIR\n\n"
        "With --keep-alias DURATION the old name stays as an alias (REGISTRY/aliases/OLD.json) until\n"
        "it expires: commands addressed to OLD reach the same agent, printing one note on standard\n"
        "error, and no new agent may register as OLD while the alias lives. Without it the old name\n"
        "is gone at once, as before. `agentctl alias list` shows live aliases, `agentctl alias rm\n"
        "OLD` removes one early; an expired alias is removed the next time it is met.\n\n"
        "Chat bindings (#2818 agentctl-rename-binding-guard): rename scans the bridges registered\n"
        "for discovery in the registry, plus any --bridge-state DIR (repeatable), for active thread\n"
        "bindings for the agent's generation token (current or former), or a legacy empty-token\n"
        "binding naming the old name. With any\n"
        "found it refuses by default, listing each thread and the two flags, and renames nothing,\n"
        "unless one flag is given: --move-bindings carries each binding to the new name inside the\n"
        "rename journal and queues an [agentctl chat bridge] notice in each thread for the\n"
        "bridge to post; --end-bindings ends each binding with reason renamed and queues an\n"
        "[agentctl chat bridge] notice saying later messages there go to the coordinator.\n"
        "--keep-alias does not waive the refusal. The result reports the bindings handled\n"
        "and lists any bridge the scan could not check prominently (also on standard error),\n"
        "never as empty; bridges not registered for discovery\n"
        "and not named with --bridge-state were not checked. A bridge whose bindings cannot be read\n"
        "refuses the rename. The bindings and their bridge are the Rust edition's; this edition\n"
        "guards its rename against stranding them. Exit status: 0 on success; 1 when the binding\n"
        "guard refuses; 69 when Herdr is unavailable; 75 for another rename failure; 2 for a usage error.")
    alias = command("alias", "Show or remove the old names kept by `rename --keep-alias`.",
        "agentctl alias list")
    alias_commands = alias.add_subparsers(dest="alias_command", required=True, metavar="COMMAND")
    alias_list = alias_commands.add_parser("list", help="list the live rename aliases as JSON (expired ones are removed)",
        allow_abbrev=False, description="List the live rename aliases kept by rename --keep-alias as JSON, removing expired aliases as they are encountered; takes no name.")
    root.share_stop_context(alias_list)
    _common(alias_list, inherited=True)
    alias_rm = alias_commands.add_parser("rm", help="remove one alias now; the old name is unknown afterwards",
        allow_abbrev=False, description="Remove the one rename alias NAME immediately so the old name stops resolving and is unknown afterwards; the renamed session itself is unchanged.")
    root.share_stop_context(alias_rm)
    _common(alias_rm, inherited=True)
    alias_rm.add_argument("name", metavar="NAME", help="registered session name (lowercase letters, digits, hyphens)")
    anchor = command("anchor", "Pin the terminal and foreground harness process of an agent whose record pins no "
        "harness process, after checking that its pane runs the intended agent. Input to an agent with no pinned harness "
        "process or observed native session is refused. For a Muse pane or root slot relay, whose process is "
        "pinned at launch, only record that process's launch spec.",
        "agentctl anchor reviewer", named=True)
    anchor.add_argument("--replace", action="store_true",
        help="replace anchors that no longer match (the pane may hold another program; inspect it first)")
    anchor.add_argument("--session-id", metavar="ID",
        help="native conversation id to record in the launch spec when Herdr reports none; a Claude agent "
        "anchoring itself can pass \"$CLAUDE_CODE_SESSION_ID\". Refused if it contradicts Herdr's report or a session the record already holds; use --new-conversation to change conversations. "
        "Default: Herdr's report, then the conversation the harness command line selects")
    anchor.add_argument("--new-conversation", action="store_true",
        help="with --replace --session-id NEW, rebind the record to a fresh conversation running in its "
        "live pane (#987); refused unless the pane's foreground resumes that new session")
    pending_choice = anchor.add_mutually_exclusive_group()
    pending_choice.add_argument("--deliver-pending", action="store_true",
        help="with --new-conversation: keep the prompts queued for the old conversation and deliver them to "
        "the new one. Without this or --cancel-pending, the rebind refuses while any prompt waits and lists "
        "them with their age")
    pending_choice.add_argument("--cancel-pending", action="store_true",
        help="with --new-conversation: cancel the prompts queued for the old conversation, untyped (the "
        "Rust edition only; this edition refuses it while prompts wait)")
    redact = command("redact", "Rewrite a literal string to [redacted] across one agent's processed queue and events "
        "(and, with --include-archived, its archived records' processed queues). Event logs are rewritten only when "
        "the agent is stopped. Never touches the live inbox or in-flight entries; refuses while the agent is "
        "mid-delivery. Uncovered: queue/failed and queue/cancelled, agent.json, misroutes/readback, chat bridge "
        "state, harness transcripts.",
        "agentctl redact reviewer --literal SECRET --dry-run", named=True)
    redact_group = redact.add_mutually_exclusive_group(required=True)
    redact_group.add_argument("--literal", help="literal string to rewrite to [redacted] inside JSON string values. WARNING: visible in argv, process listings and shell history — prefer --literal-file")
    redact_group.add_argument("--literal-file", help="read the literal from a file (one trailing newline stripped); keeps it out of argv")
    redact_group.add_argument("--literal-stdin", action="store_true", help="read the literal from standard input (one trailing newline stripped)")
    redact.add_argument("--no-backup", action="store_true",
        help="do not back up touched files first (backups contain the literal; retention is yours to manage)")
    redact.add_argument("--include-archived", action="store_true",
        help="also rewrite the agent's archived records' processed queues and events")
    redact.add_argument("--dry-run", action="store_true", help="list the files and match counts without writing anything")
    doctor = command("doctor", "Compare every registry record with what runs it -- live Herdr state, or a headless wrapper over its control socket with its queue and event log (#3091) -- and report each mismatch, including under registry a bridged team that does not link the agentctl-chat skill in .agents/skills and .claude/skills or at user level (#3136). "
        "Read-only unless --repair-labels or --archived-native-sessions-apply. Exit 0 when clean, 1 with findings; the archived-session report exits 0.",
        "agentctl doctor")
    doctor.add_argument("--repair-labels", action="store_true",
        help="restore the tab label and Herdr agent name of owned agents whose every other anchor still matches")
    doctor.add_argument("--archived-native-sessions", action="store_true",
        help="report archived records that kept no native session, matched by cwd and lifetime from the full Claude, Codex, and Muse stores (heads only) or a session the record already names; inference, not proof; writes nothing and shows only a truncated session fingerprint")
    doctor.add_argument("--archived-native-sessions-apply", action="store_true",
        help="report as --archived-native-sessions and fill only appliable exactly-one matches into the existing native_session field (explicit registry write; stale-registration, turn-runner, and pending-revive rows stay report-only)")
    doctor.add_argument("--show-full-session-ids", action="store_true",
        help="report as --archived-native-sessions, showing full session ids instead of truncated fingerprints")
    _json_argument(doctor, "the report with schema agentctl-doctor/v1, or "
                   "agentctl-doctor-archived-native-sessions/v1 for an archived-session report")
    list_command = command("list", "List every registered session, including unavailable and failed launches, in the owner ordering: lead, coordinators by transitive report count, thread-pinned workers, then other workers. Every row carries the registry tab_hygiene object (state on, off, pinned-off, or unknown; via watch, timer, foreground, or none), except on a host with no systemctl, no foreground watch and no pin, where an ordinary command says nothing about gardening -- no object and no warning (#3402); a pin, a foreground watch, or a systemctl that is there and failing keeps its object. When gardening is off, one stderr warning names agentctl tabs enable. Every row also carries unchecked_bridges (#3085), the journal-bearing bridges the ordering could not judge; where no row stands, stderr names each one. A probed interactive Claude Code, Codex or Muse row reports the latest model its transcript tail names (#2838) as resolved_model and effective_model, in the row only; model_source still names the declared model's source, and unreadable, timed-out, unprobed, headless and unknown rows keep the stored fields.", "agentctl list")
    list_command.add_argument("--show-argv", action="store_true",
        help="show full launch argument values in each row's launch spec (default: flag names only, values elided)")
    list_command.add_argument("--no-probe", action="store_true",
        help="skip the live probe of every agent: print each agent's registry record only, with no Herdr call (record-only rows carry no live status fields)")
    _json_argument(list_command, "schema agentctl-list/v1, the resolved registry that answered, "
                   "and the same rows under agents")
    capabilities = command("capabilities",
        "Show the adapters and services available in this installation.", "agentctl capabilities")
    _json_argument(capabilities, "the same object with schema agentctl-capabilities/v1")
    status_command = command("status", "Inspect saved identity, runtime state, and supported operations. The report carries the registry tab_hygiene object (state on, off, pinned-off, or unknown; via watch, timer, foreground, or none), except on a host with no systemctl, no foreground watch and no pin, where an ordinary command says nothing about gardening -- no object and no warning (#3402); a pin, a foreground watch, or a systemctl that is there and failing keeps its object. When gardening is off, one stderr warning names agentctl tabs enable. A probed interactive Claude Code, Codex or Muse row reports the latest model its transcript tail names (#2838) as resolved_model and effective_model, in the row only; model_source still names the declared model's source, and unreadable, timed-out, unprobed, headless and unknown rows keep the stored fields.", "agentctl status reviewer", named=True)
    status_command.add_argument("--show-argv", action="store_true",
        help="show full launch argument values in the launch spec (default: flag names only, values elided)")
    status_command.add_argument("--message", metavar="MESSAGE_ID",
        help="print only the definite state of this queued prompt (what `agentctl adv delivery receipt NAME ID` prints, with its exit status: 0 delivered, 75 pending/held/inflight, 76 failed, 65 cancelled, 1 unknown), including its recipient token marker, deadline, and resend decision (#2874)")
    _json_argument(status_command, "the status with schema agentctl-status/v1 in place of the "
                   "record's storage schema, or a --message receipt with agentctl-receipt/v1")
    send = command("send", "Submit follow-up work; uncertain delivery is retained for inspection. In a slot box, send relays to the host. Every prompt opens with its sender header: a message starting with / is delivered as attributed text unless sent with --raw-slash by a positively proven sender (the Rust edition only; this edition refuses --raw-slash) (#2838).",
        "agentctl send reviewer 'Please check the cancellation path too'", named=True)
    _message(send)
    _delivery(send)
    send.add_argument("--message-id", metavar="ID", help="caller-selected interactive request ID; an existing ID queues no second copy and answers the state every copy decides together (a claim, a processed record, a decisive filing, a cancelled copy, then pending), with a failed filing rechecked and requeued only on proven non-arrival, which heals a held pending copy into that one prompt")
    send.add_argument("--supersede-key", metavar="KEY",
        help="interactive only: key naming what this prompt is the latest word on, within the target's queue; queueing sets aside every still-pending prompt with the same key untyped (kept in cancelled/ as superseded, named in the output's superseded list), so only the newest copy of a periodic notice is typed (default: no key)")
    send.add_argument("--model", metavar="MODEL", help="model override for this headless turn only")
    send.add_argument("--queue-only", action="store_true",
        help="interactive only: queue the prompt and return at once with outcome pending, without waiting for the agent's pane; the running agentctl watch types it on its next pass (at once when idle, at the next tool boundary for a working Muse or Claude Code agent), as does any later send or drain (default: off)")
    send.add_argument("--tier", choices=("update","blocker"), help="pacing tier for the Rust watcher drain; this edition refuses it, because it has no watcher and will not promise spacing it cannot deliver (default: no tier)")
    send.add_argument("--pacing-reason", help="why a blocker is time-sensitive")
    send.add_argument("--raw-slash", action="store_true",
        help="deliver one trimmed slash line bare, without the sender header, only for a positively proven sender (the owner console proof, or a coordinator proved by registry identity, never the environment alone or the text), idle-gated and proved taken by a new harness answer row (an error or intermediate row counts, so delivered never means it succeeded or completed); the Rust edition only, so this edition refuses it before relaying, migrating or queueing anything (default: off; slash-shaped text is attributed text) (#2838)")
    drain = command("drain", "Deliver safely pending interactive requests; never replay uncertain submissions. "
        "Every copy of an identifier is judged at its claim, and again after a readiness wait, so a "
        "pending copy of typed or filed work never types again: a processed record settles the set, "
        "a tombstone or a cancelled copy retires it, and a claim in flight or a decisive filing "
        "holds just that item while other ordinary work may pass, with the result naming the first "
        "duplicate hold among the prompts it selected, even where a refusing pane, a deadline or "
        "a limit stopped it before that prompt's turn; the rescan only reads, and work this drain "
        "wasn't asked to take stays out of its answer. The attempt count is judged again after "
        "readiness, and expiry won't call a clear copy carrying any typing evidence untyped. "
        "A safe ordinary archive alone doesn't bar a fresh copy, copies in a judged set that "
        "disagree on the prompt itself refuse by name with nothing written or moved, a lone "
        "misnamed pending item typing under its document's own id instead, and recovery "
        "judges a claim's copies on its original bytes before rewriting it. This edition still "
        "won't drain inbox.v2/ at all, a copy landing there before the claim included, so merging "
        "two pending lanes is the Rust edition's job. "
        "Exit 0 when every examined prompt was confirmed, 75 when prompts remain pending "
        "(not ready, held, a bound reached, or a lock timeout), 76 when one was quarantined as "
        "possibly submitted, 65 when every examined prompt was set aside untyped, and 1 "
        "when one's queue state is unknown; a quarantine outranks a remainder (#3091).",
        "agentctl drain reviewer --ready-timeout 0", named=True)
    _delivery(drain)
    receipt = command("receipt", "Say where one sent prompt ended: delivered to which pane, still in transit, filed failed "
        "with whether it reached the pane, or set aside. It reads the agent's interactive queue without changing it "
        "and prints one JSON document: agent, message_id, sender, recipient_agent, recipient_token (a sha256:<12 hex> "
        "marker of the recipient generation, never the raw token), state, pane, and resend, which says what the sender "
        "should do. A prompt a delivery order holds behind a barrier (a failed barrier included, an "
        "acknowledged archive copy too, until an operator answers it) or the brief it follows, or one "
        "behind an incomplete rename or revive, reads held with the reasons named: where both apply "
        "the journal comes first and the order stands beside it, escape included, so the resend says "
        "what the order still needs rather than promising a drain will deliver it. Beside a journal "
        "the Rust cancel works, though a busy lifecycle lock may defer it, while a "
        "same-id recheck waits for the rerun, since a resend still loads first and refuses; a failed "
        "filing there names the journal first for the same reason. In-flight work under a journal "
        "stays in flight, since it's claimed and may have typed, with the journal in its reason. "
        "An ordering item is exempt from the pending bound and blocked-pass filing and writers "
        "can't give it a not_after, so its deadline is null in flight any more than pending; ordinary work an order holds is exempt "
        "from that bound too, though its own not_after still ends it, and work a barrier has held "
        "keeps that exemption for good — its delivery_order_held_at stamp, or work queued no later "
        "than when the latest barrier settled under a build that wrote no stamp, the question this "
        "receipt and expiry share — so its deadline stays null in flight any more than pending, "
        "after the release too, apart from its own not_after. Copies of one id answer together, "
        "in a resend's order — a claim in flight, a processed record, a decisive filing, a "
        "cancelled copy, then pending — except that dated archives alone still answer failed and "
        "acknowledged here, a safe archive beside pending reads pending, and an unsafe one reads "
        "failed; there's no multiple-phase limit in either edition's resend or receipt, though "
        "the queue crate's single-phase message_artifact lookup still errors there and "
        "agent-teams still asks it. The filings answer merged "
        "first, copies that disagree on the prompt itself or name a different id than their file "
        "error by name, a pending copy beside a decisive filing won't type on its own, since the "
        "claim holds it, and an attempt-bound "
        "filing's advice says proof can reclassify it delivered and nothing can requeue it, "
        "waiting for the rerun beside a journal. There's no requeue verb and this "
        "edition has no cancel or failed ack either: the Rust edition's `agentctl cancel` always "
        "releases a holding failed or archived barrier, a processed copy beside it included, "
        "keeping the tombstone a live copy still needs and at most 2400 bytes of its reason, while a "
        "same-id resend rechecks the merged filing, only requeues on proven non-arrival and "
        "reclassifies it delivered on transcript proof, and acknowledging a filing doesn't release "
        "anything. `agentctl status NAME --message ID` prints "
        "the same document with the same exit status, and a stopped agent's prompts answer from its newest archive "
        "record, where nothing live survives into the receipt, the held reason included: no deadline, no drain "
        "typing an in-flight copy now, no drain filing a malformed order invalid, and no cancel or same-id "
        "recheck against an agent that no longer exists, only the reach verdict the filing recorded. A name "
        "whose directory isn't live while a rename or revive journal stands refuses instead, naming the "
        "journal and its rerun, since the queue isn't under that name and an archived copy can't answer for "
        "it — between a revive's archive and its publication the rerun is about to carry that very queue "
        "forward. The undelivered document a sender follows here comes from the shared printer, which names the "
        "recipient only for a typed error with a message id and one statically known target, a start whose brief "
        "stayed pending included; revive --all and restart --team print no such document, since each agent's failure "
        "becomes that agent's report row, and this edition has no relationship sends, handover, restore or services "
        "to describe beside them. Exit 0 delivered, 75 pending, held or inflight (and the journal refusal above, which prints no document), 76 failed, 65 cancelled, 1 unknown. This edition "
        "refuses a harness-wrapper or agentcloud lane by name, because its journal isn't an interactive queue "
        "directory and the Rust agentctl reads it, and it refuses a turn-runner lane differently, since its turns "
        "are numbered and carry no message id; tmux records hold a queue and answer normally.",
        "agentctl adv delivery receipt reviewer 01796601875304671607-3287431", named=True)
    receipt.add_argument("message_id", metavar="MESSAGE_ID",
        help="queue message ID the command printed (its message_id: a send, a start whose brief stayed pending, a goal), or the --message-id it was given")
    _json_argument(receipt, "the same document with schema agentctl-receipt/v1, the exit status "
                   "still saying how the prompt ended")
    command("prompts", "Inspect a blocking question; reveal collapsed forms without selecting or submitting.",
        "agentctl prompts reviewer", named=True)
    answer = command("answer", "Answer a recognized TUI question and verify it was dismissed; never retry uncertain answers.",
        "agentctl answer reviewer --option 2", named=True)
    selection = answer.add_mutually_exclusive_group(required=True)
    selection.add_argument("--option", type=_bounded_uint, metavar="N", help="one-based option number printed by prompts")
    selection.add_argument("--text", metavar="TEXT", help="literal single-line answer for a supported empty or identical-draft free-text form")
    answer.add_argument("--replace-draft", action="store_true",
        help="with --text, clear an inspected unsent draft in a single Codex free-text form; default preserves drafts")
    answer.add_argument("--confirm-dangerous", action="store_true",
        help="confirm answering a dangerous-operation permission prompt (the refusal and the answer both name the matched warning line; hook confirmations stay refused) (#2046)")
    read = command("read", "Read a terminal snapshot or a headless transcript/answer.",
        "agentctl read reviewer --lines 100", named=True)
    read.add_argument("--lines", type=_bounded_uint, default=500, metavar="COUNT", help="maximum tail/snapshot lines (default: 500)")
    read.add_argument("--output", choices=("tail", "all", "last", "since_turn"), default="tail",
        help="output boundary; last and since_turn require headless transcripts (default: tail)")
    read.add_argument("--since-turn", type=_bounded_uint, metavar="NUMBER", help="first included turn; requires --output since_turn")
    _json_argument(read, "schema agentctl-read/v1, the name, the --output value, and the text "
                   "under text, with token-shaped strings in it masked unless --show-tokens is "
                   "given; a message id sitting in pane text has that shape and the document "
                   "carries no id of its own to protect it, so it masks too")
    wait = command("wait", "Wait for readiness; readiness does not mean the goal is complete.",
        "agentctl wait reviewer --timeout 60", named=True)
    wait.add_argument("--timeout", type=_ascii_float, default=900.0, metavar="SECONDS", help="readiness deadline (default: 900 seconds)")
    revive = command("revive", "Resume a running record whose interactive harness is positively dead, in a fresh tab, by "
        "replaying its launch spec (launch_spec in status: what ran, written at start and read from the pinned process at "
        "adopt and anchor) with one explicit resume. A record without a spec is rebuilt from its launch policy and profile; "
        "an adopted record needs a spec, and its old pane is left open. "
        "Preserves the old quarantine in its archive; queued prompts are carried into the new generation and delivered once it is ready. A lane that holds recorded reports, carries coordination fields, or stands departing is the Rust edition's to revive, so this edition refuses it by name (a dry run reports it blocked) rather than reviving a stale edge; a deliberate-unowned marker alone revives here. A standing switch or replace journal fences this revive too, a pending revive beside it included, because only that journal's Rust rerun may finish it — the revive its own handoff started and a crash interrupted included — and this edition's pending-pair words give no exact rerun, so run the Rust plan for that command.",
        "agentctl revive reviewer\n  agentctl revive --all --dry-run")
    revive.add_argument("name", nargs="?", metavar="NAME", help="registered session name; required unless --all is used")
    revive.add_argument("--all", action="store_true", help="consider every registered name; continue past blocked records")
    revive.add_argument("--dry-run", action="store_true", help="print recovery plans without changing registry files, locks, tabs, or processes")
    revive.add_argument("--expected-token", metavar="TOKEN", help="require this old record generation; applies only with NAME")
    revive.add_argument("--refresh-profile", action="store_true",
        help="relaunch from the launch profile's current definition instead of the recorded launch "
        "(the Rust edition only; this edition refuses it)")
    revive.add_argument("--startup-timeout", type=_ascii_float, default=30.0, metavar="SECONDS",
        help="replacement harness startup deadline, greater than 0 and at most 300 seconds (default: 30)")

    set_effort = command("set-effort", "Record a new reasoning effort for a live headless or "
        "interactive agent, validated against its harness (the Rust edition only; this "
        "edition refuses it).",
        "agentctl set-effort coordinator high", named=True)
    set_effort.add_argument("level", metavar="LEVEL",
        help="new reasoning effort level, validated against the agent's harness")
    set_effort.add_argument("--urgent", action="store_true",
        help="allow the change while the agent is mid-turn (the running turn is never killed)")

    set_model = command("set-model", "Record a per-agent model override for relaunch, or "
        "with --live change an idle local interactive Muse pane only (the Rust edition "
        "only; this edition refuses it).",
        "agentctl set-model worker model-second --live", named=True)
    set_model.add_argument("model", metavar="MODEL",
        help="new model name, validated against the agent's harness")
    set_model.add_argument("--live", action="store_true",
        help="change an idle local Muse pane now, with no restart; uncertain input "
        "updates no metadata (default: record for relaunch only)")

    restart = command("restart", "Restart a live agent with its recorded session: exit the harness "
        "gracefully at an idle turn boundary, relaunch resuming its session, re-pin it, restore "
        "its Herdr name, transfer its slot ownership, and queue a re-arm notice (background shells, monitors and "
        "session crons do not survive). Refuses with nothing changed when the session is unknown or contradicts "
        "the running argv, when input is queued, when Muse's panel lists background items "
        "(a running shell, a watching monitor, a live sub-agent, or an unrecognised "
        "non-finished row; each is named, and --stop-background-tasks, whose consent covers "
        "the items listed at the moment of exit, stops them recorded in the report and "
        "re-arm notice), or when Claude Code, whose "
        "screen counts background work without naming it, shows its background-task exit dialog. "
        "Edition note: same-pane reuse is implemented only by the Rust edition; this edition relaunches "
        "in a fresh tab and closes the old pane (see agent-utils-986). A coordinated lane refuses here "
        "before any wait or exit, naming the Rust restart, since a restart ends in a revive this edition "
        "can't settle for it.",
        "agentctl restart reviewer --when-idle", named=False)
    restart.add_argument("name", nargs="?", metavar="NAME", help="registered session name; required unless --team is used")
    restart.add_argument("--team", action="store_true",
        help="restart every agent managed by the caller (AGENTCTL_AGENT, else the designated coordinator), workers first, never the caller")
    restart.add_argument("--stop-background-tasks", action="store_true",
        help="stop the background items Muse's panel lists at the moment of exit (running shells, watching monitors, live sub-agents, and unrecognised non-finished rows, named in the restart report and re-arm notice; the consent covers whatever is listed then, which --when-idle may reach long after the flag was given, not only the items seen when it was) and accept Claude's exit-dialog stop-tasks choice (only when the agent confirms the listed tasks are stale) (#2838)")
    restart.add_argument("--discard-queued-input", action="store_true",
        help="discard the harness's queued UI inputs that the exit would drop without replay (only when the human or coordinator confirms each is stale; what was discarded is recorded in the restart report) (#2045)")
    restart.add_argument("--refresh-profile", action="store_true",
        help="relaunch from the launch profile's current definition instead of the recorded launch "
        "(the Rust edition only; this edition refuses it)")
    restart.add_argument("--switch-profile", metavar="PROFILE",
        help="plan a cross-harness in-place switch (the Rust edition only; this edition refuses it because it has no same-pane reuse)")
    restart.add_argument("--dry-run", action="store_true",
        help="print the harness-switch plan without changing anything (Rust edition)")
    restart.add_argument("--expected-token", metavar="TOKEN",
        help="exact record generation for a harness-switch plan (Rust edition)")
    restart.add_argument("--orientation-inspected", action="store_true",
        help="you inspected the pane after a switch's teaching was cancelled, failed or lost, or its handoff notice was filed cancelled or failed, so an interrupted switch's journal may close; a notice that couldn't be queued at all still keeps the journal, because there's no filing anyone inspected, and so does a pending, held or in-flight item (the Rust edition only; this edition refuses it because it has no harness switch)")
    restart.add_argument("--when-idle", action="store_true",
        help="wait until the agent finishes its turn and is idle with nothing queued, instead of refusing")
    restart.add_argument("--wait-idle", type=_ascii_float, default=3600.0, metavar="SECONDS",
        help="how long --when-idle may wait, greater than 0 and at most 3600 seconds (default: 3600)")
    restart.add_argument("--startup-timeout", type=_ascii_float, default=30.0, metavar="SECONDS",
        help="replacement harness startup deadline, greater than 0 and at most 300 seconds (default: 30)")

    promote = command("promote", "Mark a launch_failed record running when its harness is in fact live: Herdr reports "
        "the launched harness in the recorded pane, tab, workspace and cwd, the Herdr agent name still points there, and "
        "the harness is the pane's only foreground process. Pins that process and terminal; never touches the tab, pane, "
        "or process. Use it when a readiness wait timed out on a harness that runs fine. A standing "
        "switch or replace journal fences it, because promote rewrites bytes that journal "
        "pins, and the refusal names the owed handoff and the Rust rerun.",
        "agentctl promote reviewer", named=True)
    promote.add_argument("--expected-token", metavar="TOKEN", help="require this record generation")

    stop = command("stop", "Stop an owned runtime, or unregister an adopted runtime without closing it, and archive state. A lane that holds recorded reports, carries coordination fields, or stands departing is the Rust edition's to stop, so this edition refuses it by name rather than stranding its span; a deliberate-unowned marker alone stops here.",
        "agentctl stop reviewer\nagentctl stop reviewer --retire-dead-adoption --expected-token TOKEN --expected-record-sha256 SHA256", named=True)
    stop.add_argument("--expected-token", metavar="TOKEN",
        help="require this exact current registry generation (raw token or its sha256:<12 hex> marker); mandatory for dead managed or adopted recovery")
    adoption_recovery = stop.add_mutually_exclusive_group()
    adoption_recovery.add_argument("--recover-legacy-adoption", action="store_true",
        help="recover an identity-less dead adopted row without changing its pane; requires --expected-token and --expected-record-sha256")
    adoption_recovery.add_argument("--retire-dead-native", action="store_true",
        help="archive a running, stopping, or launch-failed native record whose Herdr agent is gone (previous-boot proof overrides a stale Herdr agent object) (stop only)")
    adoption_recovery.add_argument("--retire-dead-adoption", action="store_true",
        help="archive a running adopted record whose pinned harness is dead, without querying Herdr; requires --expected-token and --expected-record-sha256")
    stop.add_argument("--expected-record-sha256", metavar="SHA256",
        help="exact lowercase 64-hex SHA-256 of raw agent.json bytes; requires --recover-legacy-adoption, --retire-dead-adoption, or --retire-dead-native")
    stop.add_argument("--discard-queued-input", action="store_true",
        help="discard the harness's queued UI inputs that closing the pane would drop without replay (only when the human or coordinator confirms each is stale; what was discarded is recorded in the stop report) (#2045)")
    stop.add_argument("--keep-slot", action="store_true",
        help="retire the harness and its recorded pane while keeping its wrkslots slot untouched, awaiting a coordinator decision: wrkslots is not consulted at all (no slot-blockers judgement, no removal), so a handed-off, released, dirty, or successor-held slot does not refuse the stop; every agentctl identity, sibling-pane, and queued-input guard still applies, there is no idle check (a working lane can be closed and its undelivered prompts are stranded-cancelled as in any stop), and later wrkslots removal judges the slot by its own rules (interactive records holding a slot only in this edition; a slotted headless lane is the Rust edition's, #3328) (#3000)")
    stop.epilog = keep_slot_teardown("agentctl") + "\n\n" + (stop.epilog or "")
    attach_self = command("attach-self",
        "Show the agentcloud session this process runs in through its viewer in a Herdr tab and "
        "register it (Rust edition only; this edition refuses).",
        "agentctl attach-self coordinator --cwd .", named=True)
    attach_self.add_argument("--cwd", default=".", metavar="DIR",
        help="directory recorded for the session (default: current directory)")
    attach_self.add_argument("--workspace-id", metavar="ID", help="existing Herdr workspace ID")
    attach_self.add_argument("--startup-timeout", type=_ascii_float, default=30.0, metavar="SECONDS",
        help="viewer startup deadline, greater than 0 and at most 300 seconds (default: 30)")
    for rust_only, purpose, example in (
        ("restore", "Bring the coordinator team back after the host restarts, and move the watch settings still in restore.json into watch.json with restore --migrate-watch-settings (previewing unless --apply) (Rust edition only; this edition refuses).",
         "agentctl --registry ~/project/.agentctl restore --dry-run"),
        ("restore-teams", "Restore every team a teams file or repeated --registry filters name, in one host "
         "command (Rust edition only; this edition refuses).",
         "agentctl restore-teams --registry ~/project/.agentctl"),
        ("install-units", "Write the user units that restore the team at boot, and with --daily-turnover the daily services-turnover entry and its timer pair (Rust edition only; this edition refuses).",
         "agentctl install-units --dest ~/.config/systemd/user --dry-run"),
        ("watch", "Check and repair Herdr, configured units and timers, the daily turnover timer, and slot images (Rust edition only; this "
         "edition refuses).", "agentctl watch --once --check-only"),
        ("watch-agents", "Watch every registered agent and tell the coordinator when one finished its turn with a "
         "verdict, is at a prompt, idle without a verdict, stalled, or dead (Rust edition only; this edition refuses).",
         "agentctl watch-agents --coordinator coordinator --once --check-only"),
        ("replace", "Give a finished lane a new task in a fresh session, ending its old "
                     "session and relaunching it in the same pane, tab and slot with your brief first "
                     "(Rust edition only; this edition refuses it because it has no same-pane reuse).",
         "agentctl replace mu-foo --file brief.md"),
        ("hold", "Record that an agent lands after another, for watch-agents to announce (Rust edition only; this "
         "edition refuses).", "agentctl hold cl-ingest --after cl-dedupe"),
        ("coordinator", "Show, set, or clear this registry's designated coordinator, repair reports an "
         "earlier replacement stranded, or prune the host coordinator index (Rust edition only; this "
         "edition refuses): a Rust set that replaces one generation with another rewires the old "
         "generation's reports first, clearing the new root's own manager edge where those edges "
         "would close a raw cycle (#3129), and `agentctl coordinator repair-reports [--from OLD] "
         "[--apply]` audits reports whose managed_by names that coordinator and this registry with a "
         "token no readable record answers to -- writing nothing by default -- and rewires them with "
         "--apply, which refuses while any record is unreadable and never claims an unowned or "
         "other-registry lane.",
         "agentctl coordinator show\n  agentctl coordinator repair-reports\n"
         "  agentctl coordinator repair-reports --apply"),
        ("manage", "Change which agent controls a registered agent (Rust edition only; this edition refuses): "
                   "`agentctl manage NAME [--by MANAGER | --clear] [--pin | --unpin]`, where neither "
                   "manager flag means the "
                   "ancestry-proved calling agent takes over and --clear leaves the agent answering to "
                   "the designated coordinator. A move that would both increase the destination "
                   "manager's live effective direct reports and leave it over direct_report_cap in "
                   "REGISTRY/settings.json (default 8, 0 off, warning at 6) refuses with exit 1; a "
                   "no-increase move, a stopped agent, or a retry is allowed, and --pin and --unpin are "
                   "exempt. The destination must be real -- the coordinator, a granted "
                   "manager, or the lane's own creator -- and --clear on a lane whose edge "
                   "counted stamps a deliberate-unowned marker, so it counts against the "
                   "coordinator in every later check; `agentctl park` is where finished lanes "
                   "go.",
         "agentctl manage worker-1 --by lieutenant\n  agentctl manage worker-1 --clear\n  agentctl manage worker-1"),
        ("delegate", "Move a subset of one manager's effective direct reports (stopped lanes may move) "
                     "to an existing live "
                     "sub-coordinator with one brief (Rust edition only; this edition refuses): "
                     "`agentctl delegate --to SUB NAME... --brief-file PATH [--dry-run]`. --to SUB and "
                     "--brief-file PATH are required and at least one NAME is given; reports not already "
                     "under SUB must share one effective parent and be "
                     "neither the root nor SUB, with no duplicate and no cycle, and one bad name moves "
                     "nothing. A move that would both increase SUB's live effective direct reports and "
                     "leave it over direct_report_cap in REGISTRY/settings.json (default 8, 0 off, "
                     "warning at 6) refuses with exit 1. One message with the caller's brief and a "
                     "generated roster queues to SUB only, a retry briefs nobody twice, and --dry-run "
                     "(default: off) prints the validated move and counts and writes and sends nothing. "
                     "Output is one JSON document either way. A target with no manager role "
                     "gets the grant in the same command, which needs standing over the target "
                     "and the reports' source, and the generated charter goes last and says it "
                     "wins.",
         "agentctl delegate --to lieutenant worker-1 worker-2 --brief-file brief.md\n"
         "  agentctl delegate --to lieutenant worker-1 worker-2 --brief-file brief.md --dry-run"),
        ("manager", "Grant, revoke, decline, or list explicit manager roles, the role that lets "
                    "an agent hold reports it did not itself create (Rust edition only; this "
                    "edition refuses): `agentctl manager grant NAME [--brief-file PATH]`, "
                    "`manager revoke NAME`, `manager decline`, and `manager list`. The owner "
                    "console and the designated coordinator grant anyone but the coordinator, a "
                    "granted manager grants inside its own role-effective subtree, and a "
                    "creation-only manager grants nobody. The charter agentctl generates goes "
                    "last and says it wins over a brief that contradicts it, decline is the "
                    "proved caller giving its own role back so it takes no name, and decline and "
                    "revoke stick until a fresh grant. A finished worker never holds reports, so "
                    "a parked, finished, or departing lane refuses as a target. Every verb prints "
                    "one JSON document; exit 1 for a validation refusal and 75 for a write or "
                    "charter-send failure.",
         "agentctl manager grant lieutenant --brief-file brief.md\n"
         "  agentctl manager list\n  agentctl manager decline"),
        ("park", "Park finished or idle lanes on the coordinator's own list, with a reason and a "
                 "date by which somebody looks again (Rust edition only; this edition refuses): "
                 "`agentctl park NAME... --reason TEXT --review-in DAYS [--dry-run]`. Parking is "
                 "a field on the lane, not an edge to a worker, so a parked lane reports to the "
                 "designated coordinator and spends no span until its review passes, when it "
                 "counts again and its held routine notices go out together. Parking quiets "
                 "bookkeeping, never alarms. --reason is one bounded line and --review-in is "
                 "more than 0 and at most 7 days, both required; only the coordinator or the "
                 "owner console parks, and a manager with live reports, the coordinator, and a "
                 "stopped lane refuse. --dry-run (default: off) writes nothing. Output is one "
                 "JSON document either way.",
         "agentctl park lane-a lane-b --reason 'finished; awaiting retirement' --review-in 2\n"
         "  agentctl park lane-a --reason 'waiting on an upstream fix' --review-in 0.5 --dry-run"),
        ("unpark", "Take lanes off the coordinator's parked list (Rust edition only; this "
                   "edition refuses): `agentctl unpark NAME... [--dry-run]`. The remembered "
                   "manager comes back only when that edge still resolves, is authorized now, "
                   "and closes no cycle; otherwise the lane lands on the designated coordinator, "
                   "or takes the deliberate-unowned marker when no designation resolves. The cap "
                   "judges the result as a move, so an unpark that would increase a manager past "
                   "direct_report_cap in REGISTRY/settings.json (default 8, 0 off) refuses with "
                   "exit 1. --dry-run (default: off) writes nothing. Output is one JSON document "
                   "either way.",
         "agentctl unpark lane-a --dry-run\n  agentctl unpark lane-a lane-b"),
        ("org", "Move the control tree without losing who reports to whom, or name a team "
                "speaker (Rust edition only; this edition refuses): `agentctl org move --root "
                "NAME [--dry-run] [--json]` inserts a new root above the current coordinator, "
                "which keeps only the span its authorized edges prove, under a preservation "
                "grant where it can still hold reports; parked and deliberate-unowned lanes "
                "follow the designation, while free, stale, malformed, self, foreign and "
                "cycle-cut lanes display under whichever root stands, records untouched, "
                "because looking like a report never proved one. `agentctl org move NAME "
                "--under PARENT [--dry-run] [--json]` moves one agent and its subtree, "
                "pinning a roll-up the move would otherwise carry with it and never "
                "touching a parked lane or an authorized edge already in use. Text is "
                "the default, with before and after trees; --json prints schema "
                "agentctl-org-move/v1. --dry-run (default: off) takes no locks and writes "
                "nothing, a real run reads the registry back under its locks, ambiguous cases "
                "refuse by name with exit 1, and a partial write or read-back mismatch is exit "
                "75 with the repeat command. The --under form refuses a destination it would "
                "increase past direct_report_cap, while pins and --root only warn. `agentctl org "
                "speaker grant NAME`, `revoke NAME`, and `list` manage the root-granted team "
                "speaker: the proved coordinator or the owner console grants and revokes, list "
                "prints schema agentctl-team-speakers/v1 with no raw token, and a new root "
                "makes a grant not current. `agentctl org audit [--json]` is the partial read "
                "a registry with something wrong in it needs: unclassified managers and where "
                "their reports roll up to, finished managers, overdue parks, standing "
                "departures, unreadable records, and every finding's remedy, writing nothing "
                "and creating no lock file. `agentctl org departure cancel NAME [--token TOKEN]` "
                "clears a departure a stop or replace left standing, with --token naming an "
                "older generation a successor has replaced.",
         "agentctl org move --root liaison --dry-run\n"
         "  agentctl org move lane-a --under lieutenant\n"
         "  agentctl org speaker grant lieutenant\n"
         "  agentctl org speaker list\n  agentctl org audit --json\n"
         "  agentctl org departure cancel lane-a"),
        ("set", "Change a registered agent's durable settings, such as whether it is a standing agent (Rust "
         "edition only; this edition refuses).", "agentctl set reviewer-1 --standing"),
        ("purpose", "Show, set, or clear the one-line purpose recorded for an agent (Rust edition only; this "
         "edition refuses).", "agentctl purpose reviewer-1 'Review the parser change'"),
        ("tree", "Print the control tree of coordinator, managers, and workers, team speakers included (Rust edition only; this "
         "edition refuses).", "agentctl tree"),
        ("progress", "Declare what counts as progress for an agent, for watch-agents to judge (Rust edition only; "
         "this edition refuses).", "agentctl progress lane-a --file status.md --hours 6"),
    ):
        command(rust_only, purpose, example)
    for name, purpose in (
        ("attach", "Focus the session's terminal for direct inspection and interaction."),
        ("pause", "Pause automated input while allowing an active turn to finish."),
        ("resume", "Allow automated input after human interaction; clear any unfinished composer draft first."),
        ("reset", "Clear an idle headless worker's conversation context."),
        ("repair", "Recreate a live headless turn-runner worker's terminal presentation. "
         "Repair of a headless harness-wrapper record, which recreates its proven-dead "
         "console viewer, is implemented only by the Rust edition; this edition refuses "
         "that record class by name, a wrapper Codex lane included, though its scans, "
         "doctor and session census still read one."),
    ):
        command(name, purpose, f"agentctl {name} reviewer", named=True)
    goal = command("goal", "Inspect or set an interactive agent's goal (native /goal and "
        "native state for Codex; a plain goal instruction for other harnesses).",
        "agentctl goal reviewer 'Finish reviewing cancellation behavior'", named=True)
    _message(goal)
    _delivery(goal)
    goal.add_argument("--goal-command-json", metavar="JSON", help="native goal RPC command as a nonempty JSON array of arguments")
    bind = command("bind-session", "Bind an explicitly reported interactive conversation ID for goal inspection.",
        "agentctl bind-session reviewer SESSION_ID", named=True)
    bind.add_argument("session", metavar="SESSION", help="native conversation ID reported by the harness")
    bind.add_argument("--goal-command-json", metavar="JSON", help="native goal RPC command as a nonempty JSON array of arguments")
    bind_profile = command("bind-profile", "Attach a launch profile to an existing agent, pinned to its exact token.",
        "agentctl bind-profile reviewer --profile fast --expected-token TOKEN", named=True)
    bind_profile.add_argument("--profile", required=True, metavar="NAME",
        help="launch profile name to attach: the profile must exist and name this agent's harness kind (required)")
    bind_profile.add_argument("--expected-token", required=True, metavar="TOKEN",
        help="the record's exact current token; binding refuses unless it still matches (required)")
    migrate = command("migrate", "Move an idle headless worker while preserving its conversation and queue.",
        "agentctl migrate worker --backend herdr", named=True)
    migrate.add_argument("--backend", choices=("herdr", "tmux"), required=True, help="destination terminal host")
    migrate.add_argument("--mode", choices=("interactive", "headless"), help="destination execution mode; default: retain current mode")
    migrate_layout = command("migrate-layout",
        "Move a registry's agents from the old layout (REGISTRY/NAME/, REGISTRY/.NAME.lock) to layout 2 "
        "(REGISTRY/agents/NAME/, REGISTRY/locks/NAME.lock), so the registry's fixed files are not buried among "
        "per-agent entries. Reports what it would do unless --apply.",
        "agentctl --registry ~/project/.agentctl migrate-layout --apply")
    migrate_layout.add_argument("--apply", action="store_true",
        help="move the agents and delete the old lock files (default: only report what would happen)")
    migrate_layout.add_argument("--wait", type=_ascii_float, default=10.0, metavar="SECONDS",
        help="seconds to wait for a busy agent or registry lock before leaving that agent where it is (default: 10)")
    migrate_layout.epilog = (migrate_layout.epilog or "") + (
        "\n\nEach agent moves by one atomic rename while agentctl holds its old and new lifecycle locks and the\n"
        "registry's identity lock; a rerun after a crash continues. An agent another process uses, whose record names\n"
        "paths inside its directory (a turn runner's home), or whose old and new lifecycle locks the migration's one\n"
        "ordinary-rank acquisition cannot take within --wait is listed under left. That acquisition checks both\n"
        "layouts' urgent and watcher gates across both lock attempts and holds neither lock while it waits, and a\n"
        "waiter that resolved layout 1 registers on or checks both layouts' gates in its own one acquisition, so\n"
        "neither this migration nor ordinary work that resolves layout 2 after the move can pass a registered\n"
        "urgent or watcher waiter before the 300 s deference cap; when the move went first, that waiter already\n"
        "holds the layout-2 lock. A name with a directory in both layouts is listed under conflicts and never\n"
        "touched. Running it again changes nothing.\n"
        "Exit 0, or 1 when something was left or conflicts. Commands that change an agent run the same migration\n"
        "first without waiting for any lock (AGENTCTL_LAYOUT_AUTO_MIGRATE=0 turns that off). Builds older than layout 2 cannot see\n"
        "moved agents and refuse the registry: upgrade every agentctl and agent-teams that uses it, and the wrkslots\n"
        "liveness probe copies, before migrating. The old layout stays readable until 2026-11-26.")
    kill_pid = command("kill-pid", "Signal one PID only when its command line and start time match what you "
        "recorded, and never a thread, the user manager, the Herdr server, another unit's main "
        "process, or a process this team cannot prove it owns. Refusals print the reason and exit 1. "
        "Run it in the host PID namespace, or queue the team driver's kill-pid action with team act: "
        "a descendant namespace, a damaged registry or relevant configuration, an unproved process "
        "and a user-manager unit list that cannot be run, timed out, failed, ran past a cap or did "
        "not parse whole all refuse before any signal, never as empty state. The user manager is "
        "the user@ main process, proved by its exact program and first argument or its init.scope "
        "cgroup; the configured herdr_unit main process refuses however it is renamed or listed. "
        "REGISTRY/kill-pid.jsonl is opened, proved private and locked before the signal, the full "
        "process identity is rechecked, through a pinned pidfd where the kernel has them (a "
        "numeric signal only where pidfds do not exist), and one line is written and synced "
        "after it: log-unproved sent nothing, log-failed says the signal was sent. A unit role can "
        "still change after the list is read, because the pidfd proves the same process, not the "
        "same role, and this direct command carries no boot id (the team action does). A "
        "command-line mismatch names only pid and comm, and the success report and log record pid, "
        "comm and a command-line SHA-256, never the command line. Use this instead of a raw kill.",
        "agentctl kill-pid 1234 --expect-cmdline 'sleep 60' --expect-start 987654")
    kill_pid.add_argument("pid", type=_u64, metavar="PID", help="the single process to signal")
    kill_pid.add_argument("--expect-cmdline", required=True, metavar="TEXT",
        help="text the process's command line (argv joined with spaces) must contain; record it from "
             "/proc/PID/cmdline before you need it (required)")
    kill_pid.add_argument("--expect-start", required=True, type=_u64, metavar="TIME",
        help="the process start time in clock ticks, field 22 of /proc/PID/stat; a mismatch means the "
             "PID was reused and the kill is refused (required)")
    kill_pid.add_argument("--signal", dest="signal_name", choices=tuple(_KILL_SIGNALS), default="TERM",
        metavar="NAME", help="signal to send: TERM, KILL, INT, HUP, QUIT, USR1, USR2 or CONT (default: TERM)")
    command("orientation", "Print the one-time orientation a fresh conversation gets, for the calling agent. "
        "It names the agent where agentctl can tell who called (the ancestry-proved caller, else "
        "AGENTCTL_AGENT when a record answers to it), who it answers to (the nearest reachable manager on its "
        "role-effective tree, so a nominal, finished, departing or parked manager isn't named, else the designated coordinator where it's reachable too), the verdict "
        "words it may claim, and how to message other agents; an unknown caller gets the same text with blanks "
        "rather than an error, and every record class counts, so a headless coordinator can be named and a cloud "
        "caller gets the cloud paragraph. The verdict words are done_markers in REGISTRY/settings.json (1 to 16 "
        "markers of 1 to 64 bytes each, no duplicates, no leading or trailing whitespace, no control, direction, line-separator, default-ignorable or "
        "interlinear-annotation character, and no first character the verdict parsers strip (whitespace, *, _, # or a reply bullet); with "
        "exactly two the order is finished, then blocked; absent is DONE: and BLOCKED:, and a present but unusable "
        "value is the default whole with a warning). Nothing routine repeats this text: a fresh brief carries it once, "
        "resumed conversations and ordinary sends don't, and this command renders the template from the registry's current settings rather than replaying what a lane taught earlier received. It reads "
        "only, so it migrates and writes nothing, a registry that doesn't exist yet included.",
        "agentctl orientation")
    command("quickstart", "Print a short working setup, available offline.", "agentctl quickstart")
    command("userguide", "Print the complete installed operator guide.", "agentctl userguide")
    profiles = command("profiles", "List safe metadata for ignored private launch profiles.",
        "agentctl profiles --cwd /work/project")
    profiles.add_argument("--cwd", default=".", metavar="DIR",
        help="project directory containing .agentctl/profiles.json (default: current directory); "
             "when it has none, the profiles.json beside a registry named .agentctl is listed")
    _json_argument(profiles, "the same listing with schema agentctl-profiles-listing/v1")
    skill = commands.add_parser("skill", help="Install the bundled agentctl harness skill.",
        description="Install the bundled agentctl harness skill.", allow_abbrev=False)
    root.share_stop_context(skill)
    _common(skill, inherited=True)
    skill_commands = skill.add_subparsers(dest="skill_command", required=True, metavar="COMMAND")
    install = skill_commands.add_parser("install", help="Install for Codex, Claude, and Muse.", allow_abbrev=False, description="Install the bundled agentctl harness skill for Codex, Claude, and Muse (or only the --harness targets named, repeatable); --force replaces divergent regular SKILL.md content and symlinks are always refused.")
    root.share_stop_context(install)
    _common(install, inherited=True)
    install.add_argument("--harness", action="append", choices=("codex", "claude", "muse"), default=[],
        help="target harness; repeat; omission installs all supported harnesses")
    install.add_argument("--force", action="store_true",
        help="replace divergent regular SKILL.md content; symlinks are always refused")
    command("chat", "Connect Google Chat to one coordinator; use agentctl chat --help.", "agentctl chat --help")
    command("mcp", "Serve the same session operations over MCP stdio.", "agentctl mcp")
    return root


def _text(args: argparse.Namespace, *, optional: bool = False) -> str | None:
    path = getattr(args, "file", None)
    value = Path(path).read_text(encoding="utf-8") if path is not None else getattr(args, "text", None)
    if value is None and not optional:
        raise ValueError("supply instruction TEXT or --file PATH")
    if value is not None and (not isinstance(value, str) or not value.strip()):
        raise ValueError("instruction must not be empty")
    return value


def _goal_command(args: argparse.Namespace) -> list[str] | None:
    if args.goal_command_json is None:
        return None
    value: object = json.loads(args.goal_command_json)
    if not isinstance(value, list) or not value or any(not isinstance(item, str) or not item or "\0" in item for item in value):
        raise ValueError("goal command must be a nonempty JSON array of argument strings")
    return [str(item) for item in value]


#: Commands only the Rust edition implements; this edition refuses them with exit status 2.
_RUST_ONLY = ("restore", "restore-teams", "install-units", "watch", "watch-agents", "tabs", "hold", "coordinator", "manage", "delegate", "manager", "park", "unpark", "org", "set",
              "purpose", "tree", "idle", "progress", "services", "set-model", "team", "pacing", "replace")

#: Commands that change agents' state, so idle layout-1 agents move to layout 2 first (not before a
#: dry run). Everything else, reads and the chat services included, leaves the layout alone.
_WRITES_AGENTS = frozenset(("start", "adopt", "bind-profile", "move", "rename", "anchor", "promote", "stop", "revive",
                            "send", "drain", "answer", "goal", "bind-session", "pause", "resume",
                            "reset", "repair", "migrate"))


def _auto_migrate(registry: Path) -> None:
    """New writes use layout 2, and idle layout-1 agents move first (#593 registry-agents-subdir)."""
    notice = registry_layout.auto_migrate(registry)
    if notice:
        print(notice, file=sys.stderr)


class _ChdirFailure(Exception):
    """A -C directory the process couldn't enter, named as it was typed."""


def _option_like(value: str) -> bool:
    """Whether argparse would read this token as an option rather than a value.

    There's no negative-number option here, so -1 is a value argparse
    accepts, and it's a directory this scan has to accept too.
    """
    return len(value) > 1 and value.startswith("-") and re.match(r"-\.?\d", value) is None


def _apply_chdir_prefix(arguments: list[str]) -> tuple[list[str], int]:
    """Change directory for every -C before the command, and find the command.

    Chat has its own parser and the Rust-only names are refused before
    argparse runs, so something has to find the command word by hand, and
    that scan is where -C belongs: taking it out here means the directory
    is already changed when chat resolves its default state, when a
    refusal fires, and when everything else resolves a registry. It's a
    real change of directory rather than a discovery start, so every
    relative path agrees, from --registry ./x to a brief file. Repeated
    -C options accumulate as git's do, each taken from the one before it,
    and the change happens even for quickstart, because a directory that
    doesn't exist is worth naming instead of printing a guide from
    somewhere else.

    The scan knows only what the root parser accepts before the command.
    --show-tokens is skipped, which it wasn't before, so it no longer hides
    chat or a Rust-only name from the branches below. Help, --version and
    --userguide leave the parser in charge of what follows them, and an
    unknown option, a value that's missing, or a -- ends the scan, so
    argparse reports those itself. A -C after one of those endings
    therefore never reaches a command: the parser refuses it, or it was
    never an option.
    """
    value_options = ("--registry", "--state", "--herdr-bin")
    cleaned: list[str] = []
    directories: list[str] = []
    routable = True
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        if argument in value_options or argument in ("-C", "--chdir"):
            if index + 1 >= len(arguments) or _option_like(arguments[index + 1]):
                break
            if argument in ("-C", "--chdir"):
                directories.append(arguments[index + 1])
            else:
                cleaned += arguments[index:index + 2]
            index += 2
            continue
        if argument.startswith("--chdir="):
            directories.append(argument[len("--chdir="):])
        elif argument.startswith("-C="):
            directories.append(argument[len("-C="):])
        elif argument.startswith("-C") and len(argument) > 2:
            directories.append(argument[2:])
        elif any(argument.startswith(option + "=") for option in value_options):
            cleaned.append(argument)
        elif argument == "--show-tokens":
            cleaned.append(argument)
        elif argument in ("-h", "--help", "--version", "--userguide"):
            routable = False
            cleaned.append(argument)
        else:
            break
        index += 1
    rest = arguments[index:]
    for directory in directories:
        try:
            os.chdir(directory)
        except (OSError, ValueError) as exc:
            reason = exc.strerror if isinstance(exc, OSError) and exc.strerror else str(exc)
            raise _ChdirFailure(
                f"cannot change directory to '{directory}': {reason}") from exc
    return cleaned + rest, len(cleaned) if routable else len(cleaned) + len(rest)


def _adv_listing() -> str:
    lines = [
        "Advanced commands",
        "",
        "Usage: agentctl adv <GROUP> <COMMAND> [OPTIONS]",
        "",
    ]
    lines += [_help_entry(group.name, group.summary) for group in _ADV_GROUPS]
    lines += ["", *textwrap.wrap(
        "Prefixes work only inside adv: a token may be the shortest unambiguous "
        "prefix at its own level, and an exact name always wins over a longer name it "
        "prefixes. The old spellings remain hidden aliases, so nothing that spells a "
        "moved command the old way breaks; scripts should spell commands in full. "
        "Run 'agentctl adv GROUP' to list a group's commands.",
        width=_HELP_WIDTH,
    )]
    return "\n".join(lines) + "\n"


def _adv_group_listing(group: _AdvGroup) -> str:
    """One group's registered verbs, with the parser's own summaries.

    A name refused by name isn't listed: a listing that promised it and
    then refused it would overstate what this edition registers. Chat's
    summaries come from the chat parser's descriptions, imported here
    rather than at the top so the ordinary help never loads the bridge.
    """
    if group.name == "chat":
        from agentctl.chat import COMMAND_DESCRIPTIONS

        summaries = {
            name: _help_summary(text) for name, text in COMMAND_DESCRIPTIONS.items()
        }
    else:
        summaries = _command_summaries(parser())
    lines = [
        f"agentctl adv {group.name}: {group.heading}",
        "",
        f"Usage: agentctl adv {group.name} <COMMAND> [OPTIONS]",
        "",
    ]
    lines += [
        _help_entry(name, summaries[name])
        for name in group.commands if name not in group.refused
    ]
    return "\n".join(lines) + "\n"


def _adv_error(message: str) -> int:
    print(f"agentctl: {message}", file=sys.stderr)
    return 2


def _resolve_adv_prefix(token: str, names: Sequence[str]) -> tuple[str | None, tuple[str, ...]]:
    """An exact name, else a unique prefix, else the candidates in table order."""
    if token in names:
        return token, (token,)
    candidates = tuple(name for name in names if name.startswith(token))
    return (candidates[0] if len(candidates) == 1 else None), candidates


def _note_hidden_alias(old: str, new: str) -> None:
    # A terminal only, and stderr only: a caller that captures both
    # streams would break on a note it never asked for, and stdout stays
    # byte for byte what the command has always printed.
    if sys.stderr.isatty():
        print(f"agentctl: note: 'agentctl {old}' is now 'agentctl {new}'; "
              "the old spelling still works", file=sys.stderr)


def _note_alias(arguments: list[str], command_index: int) -> None:
    """Note an old spelling the scan can place, and nothing else.

    The command word is already past -C and the globals, so a value or a
    tail word can't fire this. Between ``chat`` and its verb the chat
    parser allows its own ``--state`` (bridge state, not the registry
    alias), so the scan skips that one option; help, --version,
    --userguide, an unknown option or a missing value leaves the line to
    the parser, which answers for itself.
    """
    command = arguments[command_index]
    for group in _ADV_GROUPS:
        # A refusal gets no note, on a terminal or a pipe: the old
        # spelling doesn't still work here, and the refusal has to read
        # exactly as it does under adv. That covers a name this edition
        # doesn't register and a registered Rust-only verb alike, judged
        # by the same help-flag test main() refuses with, so `watch
        # --help` still earns the note for a page that does answer.
        if group.name != "chat" and command in group.commands and command not in group.refused:
            if (command in _RUST_ONLY
                    and not {"-h", "--help"} & set(arguments[command_index + 1:])):
                return
            _note_hidden_alias(command, f"adv {group.name} {command}")
            return
    if command != "chat":
        return
    index = command_index + 1
    while index < len(arguments):
        argument = arguments[index]
        if argument == "--state":
            if index + 1 >= len(arguments) or _option_like(arguments[index + 1]):
                return
            index += 2
            continue
        if argument.startswith("--state="):
            index += 1
            continue
        break
    if index >= len(arguments):
        return
    verb = arguments[index]
    chat = next(group for group in _ADV_GROUPS if group.name == "chat")
    # deregister is the chat parser's one Rust-only refusal, so it
    # follows the top-level rule above rather than promising an old
    # spelling this edition is about to refuse.
    if verb in chat.commands and not (
            verb == "deregister"
            and not {"-h", "--help"} & set(arguments[index + 1:])):
        _note_hidden_alias(f"chat {verb}", f"adv chat {verb}")


def _apply_adv_tier(
    arguments: list[str], command_index: int,
) -> tuple[list[str], int] | int:
    """Canonicalise ``adv <group> <verb>`` after -C, or answer for it.

    ``adv`` isn't a parser subcommand, because one parser per edition is
    what makes the alias guarantee trivially true: a moved verb reaches
    exactly the parser that always owned it, with its tail untouched, so
    ``adv chat run --state DIR`` keeps bridge state and a name refused by
    name meets the same refusal. An int is a listing or a usage error the
    prescan already printed; anything else is the line main() goes on
    with. A word the -C scan couldn't place points the index past the
    end or at that word, so help, --version, --userguide, an unknown
    option and a ``--`` in command position all stay the parser's, and
    ``--`` or a value spelling ``adv`` in the tail never transforms
    because the scan never looks there.

    Globals work before ``adv`` (the -C scan skipped them) and after the
    full verb (the tail is untouched). An option in the middle is a
    usage error rather than a guess, since running from the wrong
    registry would be worse than refusing. Prefixes work only here, at
    each level on its own, with an exact name winning.
    """
    if command_index >= len(arguments):
        return arguments, command_index
    if arguments[command_index] != "adv":
        _note_alias(arguments, command_index)
        return arguments, command_index
    index = command_index + 1
    if index >= len(arguments) or arguments[index] in ("-h", "--help"):
        sys.stdout.write(_adv_listing())
        return 0
    token = arguments[index]
    # A single dash isn't an option in either edition, so it falls
    # through to the unknown-group error, as it does in Rust.
    if token.startswith("-") and token != "-":
        return _adv_error(
            f"unexpected '{token}' inside 'adv'; global options go before 'adv' "
            "or after the full command")
    name, candidates = _resolve_adv_prefix(token, [group.name for group in _ADV_GROUPS])
    if name is None:
        if candidates:
            return _adv_error(
                f"ambiguous adv prefix '{token}' in 'adv': {', '.join(candidates)}")
        groups = ", ".join(group.name for group in _ADV_GROUPS)
        return _adv_error(f"unknown adv group '{token}' (groups: {groups})")
    group = next(item for item in _ADV_GROUPS if item.name == name)
    index += 1
    if index >= len(arguments) or arguments[index] in ("-h", "--help"):
        sys.stdout.write(_adv_group_listing(group))
        return 0
    token = arguments[index]
    if token.startswith("-") and token != "-":
        return _adv_error(
            f"unexpected '{token}' inside 'adv {group.name}'; global options go "
            "before 'adv' or after the full command")
    verb, candidates = _resolve_adv_prefix(token, group.commands)
    if verb is None:
        if candidates:
            return _adv_error(
                f"ambiguous adv prefix '{token}' in 'adv {group.name}': "
                f"{', '.join(candidates)}")
        return _adv_error(
            f"unknown adv command '{token}' in 'adv {group.name}' "
            f"(run 'agentctl adv {group.name}' to list its commands)")
    canonical = ["chat", verb] if group.name == "chat" else [verb]
    return arguments[:command_index] + canonical + arguments[index + 1:], command_index


def main(argv: Sequence[str] | None = None) -> int:
    """Run the unified interface with explicit outcome exit statuses."""
    if os.environ.pop("AGENTCTL_RELAY_HOST", None):
        from agentctl import relay

        return relay.host_entry()
    arguments = list(sys.argv[1:] if argv is None else argv)
    try:
        arguments, command_index = _apply_chdir_prefix(arguments)
    except _ChdirFailure as exc:
        print(f"agentctl: {exc}", file=sys.stderr)
        return 2
    routed = _apply_adv_tier(arguments, command_index)
    if isinstance(routed, int):
        return routed
    arguments, command_index = routed
    if command_index < len(arguments) and arguments[command_index] == "chat":
        settings = argparse.ArgumentParser(prog="agentctl", add_help=False, allow_abbrev=False)
        _common(settings)
        prefix = settings.parse_args(arguments[:command_index])
        if prefix.herdr_bin != "herdr":
            settings.error("--herdr-bin applies to session commands; Chat uses its configured target adapter")
        from agentctl.chat import run_cli as chat_main
        return chat_main(arguments[command_index + 1:],
                         default_state=Path(resolve_registry(prefix.registry)) / ".chat")
    if (command_index < len(arguments) and arguments[command_index] in _RUST_ONLY
            and not {"-h", "--help"} & set(arguments[command_index + 1:])):
        guidance = "run it with the Rust agentctl (for example DAGRUN_ENGINE=rust)"
        print(f"agentctl: {arguments[command_index]} is implemented only by the Rust edition of agentctl; "
              f"{guidance}", file=sys.stderr)
        return 2
    root = parser()
    args = root.parse_args(arguments)
    if args.command == "start" and getattr(args, "takes_reports", None) is not None:
        # Rust-only (#3015), refused before registry resolution, layout
        # migration, and any start effect: this edition records no
        # control edges, so it can neither move the subset nor judge the
        # cap on the tree after the move.
        print("agentctl: --takes-reports is implemented only by the Rust edition of agentctl; "
              "run it with the Rust agentctl (for example DAGRUN_ENGINE=rust)", file=sys.stderr)
        return 2
    if args.command == "send" and getattr(args, "tier", None) is not None or getattr(args, "pacing_reason", None) is not None:
        # Rust-only (#3131): this edition has no watcher, so it can't
        # space anything. Refusing beats parsing a tier and dropping it.
        print("agentctl: --tier is implemented only by the Rust edition of agentctl; "
              "run it with the Rust agentctl (for example DAGRUN_ENGINE=rust)", file=sys.stderr)
        return 2
    if args.command == "send" and getattr(args, "raw_slash", False):
        # Rust-only (#2838), refused before registry resolution, the slot
        # relay (whose frame names only known fields, so the flag would be
        # silently dropped), layout migration and any queueing: this edition
        # has no owner-console proof, no slash harness-answer proof and no
        # inbox.v2 drain. The _RUST_ONLY wording and exit status above.
        print("agentctl: --raw-slash is implemented only by the Rust edition of agentctl; "
              "run it with the Rust agentctl (for example DAGRUN_ENGINE=rust)", file=sys.stderr)
        return 2
    # One registry resolution for every command (#1169 slot-registry-discovery).
    # Skill install keeps the raw value: it refuses --registry outright, and its
    # guard compares against the default.
    if getattr(args, "command", None) != "skill" and hasattr(args, "registry"):
        args.registry = resolve_registry(args.registry)
    if args.userguide or args.command == "userguide":
        return guide("USER_GUIDE.md")
    if args.command == "quickstart":
        return guide("QUICKSTART.md")
    if args.command is None:
        root.print_help()
        return 0
    if args.command == "mcp":
        from agentctl.mcp import _serve
        return _serve(args.registry, args.herdr_bin)
    try:
        if args.command == "orientation":
            # Before _WRITES_AGENTS below and with no Herdr call: a
            # reminder shouldn't migrate a registry, create one, or
            # need a terminal host standing.
            print(Sessions(HerdrClient(herdr_bin=args.herdr_bin),
                           args.registry).orientation_text())
            return 0
        if args.command == "capabilities":
            # Inside the try, with the other core reads: --json promises a
            # failure document, and a command outside it couldn't keep that.
            document: dict[str, object] = {
                "interactive": {"backends": ["herdr"], "harnesses": ["codex", "claude", "muse"]},
                "headless": {"backends": ["herdr", "tmux"], "harnesses": ["codex", "agy", "muse"]},
                "services": ["chat", "mcp"], "registry": args.registry}
            # Only the versioned document goes through _shown. That's where
            # the redaction belongs, and it leaves the default byte for
            # byte what scripts already parse, registry path included.
            shown = (_shown({**document, "schema": "agentctl-capabilities/v1"}, args)
                     if args.json else document)
            print(json.dumps(shown, indent=2, sort_keys=True))
            return 0
        if args.command == "profiles":
            config_root = configuration_root(args.cwd, args.registry, absent_ok=True)
            path, profiles, workspace = load_configuration(config_root, absent_ok=True)
            listing: dict[str, object] = {"path": str(path), "workspace": workspace,
                "profiles": [item.public() for item in profiles.values()]}
            # The file on disk is agentctl-profiles/v1; the listing isn't it.
            shown_listing = (_shown({**listing, "schema": "agentctl-profiles-listing/v1"}, args)
                             if args.json else listing)
            print(json.dumps(shown_listing, indent=2, sort_keys=True))
            return 0
        if args.command == "skill":
            if args.herdr_bin != "herdr" or args.registry != ".agentctl":
                raise ValueError("--registry and --herdr-bin do not apply to skill install")
            print(json.dumps(install_skill(args.harness, force=args.force), indent=2, sort_keys=True))
            return 0
        for key in ("ready_timeout", "working_timeout", "startup_timeout", "timeout"):
            value = getattr(args, key, None)
            if value is not None and (not math.isfinite(value) or value < 0 or value > 31_536_000
                or (key in ("working_timeout", "startup_timeout") and value == 0)):
                raise ValueError(f"{key.replace('_', '-')} must be finite and within its documented range")
        for key in ("max_attempts", "lines"):
            if getattr(args, key, 1) <= 0:
                raise ValueError(f"{key.replace('_', '-')} must be positive")
        if args.command == "migrate-layout":
            report = registry_layout.migrate(Path(args.registry), apply=args.apply, wait=args.wait)
            print(json.dumps(_shown(report, args), indent=2, sort_keys=True))
            return 1 if report["left"] or report["conflicts"] else 0
        if args.command == "kill-pid":
            from agentctl.killpid import KillRefused, run_kill_pid
            try:
                killed = run_kill_pid(
                    pid=args.pid, expect_cmdline=args.expect_cmdline,
                    expect_start=args.expect_start, signal_name=args.signal_name,
                    registry=Path(args.registry),
                )
            except KillRefused as exc:
                print(f"agentctl kill-pid: refused: {exc}", file=sys.stderr)
                return 1
            print(json.dumps({
                "pid": killed.pid, "signal": killed.signal_name,
                "comm": killed.comm, "cmdline_sha256": killed.cmdline_sha256,
                "starttime": killed.starttime,
                "cwd": killed.cwd, "log": str(killed.log_path),
            }, indent=2, sort_keys=True))
            return 0
        if args.command == "send":
            from agentctl import relay

            if relay.box_kind() == "slot":
                return relay.shim(args, _text(args) or "")
        if args.command in _WRITES_AGENTS and not getattr(args, "dry_run", False):
            _auto_migrate(Path(args.registry))
        sessions = Sessions(HerdrClient(herdr_bin=args.herdr_bin), args.registry)
        options: dict[str, object] = {key: getattr(args, key) for key in
            ("ready_timeout", "working_timeout", "max_attempts", "deadline") if hasattr(args, key)}
        if getattr(args, "deliver_while_working", False):
            # Only when asked: a headless worker's request schema has no such option.
            options["deliver_while_working"] = True
        result: object
        name = getattr(args, "name", "")
        if args.command == "attach-self":
            raise ValueError(
                "attach-self presents an agentcloud session, which only the Rust edition of "
                "agentctl implements; run it with the Rust agentctl"
            )
        if args.command == "start":
            profile = None
            if args.profile is not None:
                overlaps = []
                for option, value in (
                    ("--mode", args.mode), ("--harness", args.harness), ("--model", args.model),
                    ("--reasoning-effort", args.reasoning_effort),
                ):
                    if value is not None:
                        overlaps.append(option)
                if args.harness_arg:
                    overlaps.append("--harness-arg")
                if args.env:
                    overlaps.append("--env")
                if overlaps:
                    raise ValueError(f"--profile conflicts with explicit launch settings: {', '.join(overlaps)}")
                _path, available = load_profiles(configuration_root(args.cwd, args.registry))
                try:
                    profile = available[args.profile]
                except KeyError as exc:
                    raise ValueError(f"unknown profile {args.profile!r}; run agentctl profiles --cwd {args.cwd}") from exc
            if args.slot is None and (args.slot_isolation is not None or args.slot_project is not None or args.slot_checkout_alias is not None):
                raise ValueError("--slot-isolation, --slot-project and --slot-checkout-alias need --slot")
            harness = profile.harness if profile else (args.harness or "codex")
            if harness == AGENTCLOUD_HARNESS:
                selected = f"profile {profile.name!r}" if profile else "--harness agentcloud"
                raise ValueError(
                    f"{selected} uses the agentcloud adapter, which only the Rust edition of "
                    "agentctl implements; start it with the Rust agentctl, or choose a Codex, "
                    f"Claude, or Muse profile from agentctl profiles --cwd {args.cwd}"
                )
            if harness == "pi":
                selected = f"profile {profile.name!r}" if profile else "--harness pi"
                raise ValueError(
                    f"{selected} uses the Pi adapter, which only the Rust edition of "
                    "agentctl implements; start it with the Rust agentctl"
                )
            if getattr(args, "masked_paths", None):
                raise ValueError(
                    "--masked-paths is supported only by the Rust edition of agentctl; "
                    "start the agent with the Rust agentctl rather than launching unmasked"
                )
            if profile is not None and profile.masked_paths:
                raise ValueError(
                    f"profile {profile.name!r} declares masked_paths, which only the Rust edition "
                    "of agentctl implements; start the agent with the Rust agentctl rather than "
                    "launching unmasked"
                )
            if profile is not None and profile.write_sandbox:
                raise ValueError(
                    f"profile {profile.name!r} declares write_sandbox, which only the Rust "
                    "edition of agentctl implements; start the agent with the Rust agentctl "
                    "rather than launching it unboxed"
                )
            if profile is not None and profile.coordinator_lean:
                raise ValueError(
                    f"profile {profile.name!r} declares coordinator_lean, which only the Rust "
                    "edition of agentctl enforces; start the agent with the Rust agentctl rather "
                    "than launching it unconfined"
                )
            if profile is not None and profile.command_guard:
                raise ValueError(
                    f"profile {profile.name!r} declares command_guard, which only the Rust "
                    "edition of agentctl enforces; start the agent with the Rust agentctl rather "
                    "than launching it unguarded"
                )
            if profile is not None and profile.strict_mcp_config is not None:
                raise ValueError(
                    f"profile {profile.name!r} declares strict_mcp_config, which only the Rust "
                    "edition of agentctl renders; start the agent with the Rust agentctl"
                )
            if profile is not None and profile.no_mcp_servers:
                raise ValueError(
                    f"profile {profile.name!r} declares no_mcp_servers, which only the Rust edition "
                    "of agentctl renders; start the agent with the Rust agentctl"
                )
            if profile is not None and profile.unset_env:
                raise ValueError(
                    f"profile {profile.name!r} declares unset_env, which only the Rust edition "
                    "of agentctl implements; start the agent with the Rust agentctl"
                )
            mode = profile.mode if profile else (args.mode or "interactive")
            model = profile.model if profile else args.model
            reasoning_effort = profile.reasoning_effort if profile else args.reasoning_effort
            if profile is None:
                validate_raw_harness_arguments(
                    harness, args.harness_arg, label="launch",
                    structured_model=args.model is not None,
                    structured_effort=args.reasoning_effort is not None,
                    structured_resume=args.resume is not None,
                )
            if reasoning_effort is None:
                # #1216 parity (owner rule 319): effort is always declared
                # by the agentctl layer, never left to a harness or machine
                # default; the Rust edition refuses here, after raw-argument
                # validation, with this message.
                levels = effort_levels(harness)
                accepted = ", ".join(levels) if levels else (
                    "none, minimal, low, medium, high, xhigh, max, ultra"
                )
                raise ValueError(
                    f'no reasoning effort declared for harness "{harness}" '
                    f"(mode {mode}): declare reasoning_effort in the launch "
                    f"profile or pass --effort LEVEL (accepted levels: {accepted})"
                )
            harness_args = list(profile.argv) if profile else args.harness_arg
            environment = list(profile.environment) if profile else args.env
            # #1822: an interactive launch with no bypass flag refuses here,
            # profile and ad-hoc alike (a profile was already refused at load).
            # A usage refusal (exit 2), matching the Rust edition.
            if mode == "interactive":
                label = f'profile "{profile.name}"' if profile else f'agent "{name}" launch'
                flag = permission_bypass_flag(harness, harness_args)
                if flag is not None:
                    raise ValueError(
                        f'{label} (harness "{harness}") has no permission-bypass flag: '
                        f"add {flag} to its argv (every agent runs on bypass permissions; "
                        "without it the harness can park on a permission prompt with nobody answering)"
                    )
            if harness == "muse":
                probe_muse_model(model)
            brief = Path(args.file).read_text(encoding="utf-8") if args.file else args.brief
            result = sessions.start_session(name, cwd=args.cwd, mode=mode, backend=args.backend,
                harness=harness, model=model, brief=brief, purpose=args.purpose, resume=args.resume,
                reasoning_effort=reasoning_effort, harness_args=harness_args,
                environment=environment,
                workspace_id=args.workspace_id,
                startup_timeout=args.startup_timeout, ready_timeout=args.ready_timeout,
                working_timeout=args.working_timeout, max_attempts=args.max_attempts,
                slot=args.slot, slot_isolation=args.slot_isolation,
                slot_project=args.slot_project, slot_checkout_alias=args.slot_checkout_alias, profile=args.profile,
                deliver_while_working=args.deliver_while_working)
            # #2996: this edition records no control edges, but an
            # unproved caller is named exactly as the Rust edition names it.
            if (profile is None or profile.record_edges is not False) \
                    and sessions.caller_agent() is None:
                warning = (
                    f'no managed_by edge could be proved from process ancestry for "{name}"; '
                    "it answers to the designated coordinator unless a manager is recorded "
                    f"with --managed-by NAME or `agentctl manage {name} --by NAME`")
                print(f"agentctl: warning: {warning}", file=sys.stderr)
                result["managed_by_warning"] = warning
        elif args.command == "adopt":
            result = sessions.adopt(name, pane_id=args.pane,
                expected_workspace=args.workspace, expected_cwd=args.cwd,
                harness=args.harness, session=args.session, profile=args.profile)
        elif args.command == "bind-profile":
            result = sessions.bind_profile(name, args.profile, args.expected_token)
        elif args.command == "move":
            result = sessions.move_to_project_workspace(name)
        elif args.command == "list":
            result = sessions.list(show_argv=args.show_argv, no_probe=args.no_probe)
            # Per-registry gardening state (#2878), mirroring the Rust
            # edition's object and off warning exactly.
            from agentctl.tab_gardening import OFF_WARNING, ordinary_tab_hygiene_status
            hygiene = ordinary_tab_hygiene_status(sessions.registry)
            if hygiene is not None:
                if hygiene["state"] == "off":
                    print(OFF_WARNING, file=sys.stderr)
                for row in result:
                    row["tab_hygiene"] = hygiene
            if not result:
                # No row stands to carry the ordering facts (#3085).
                for bridge in sessions.unchecked_bridges:
                    print(f"agentctl: unchecked bridge: {bridge}", file=sys.stderr)
            # The versioned form is the one shape that needs an envelope,
            # because a bare array has nowhere to put a version. It names
            # the registry that answered, which is worth having precisely
            # because discovery can now find one above you. The rows are
            # finished first, capabilities and hygiene included, and the
            # incomplete-listing exit reads them rather than the envelope.
            listing_document: object = (
                {"schema": "agentctl-list/v1", "registry": str(sessions.registry),
                 "agents": result}
                if args.json else result
            )
            # Flush at once: the listing is complete (every probe was
            # joined inside list()), and a reader of a pipe should see
            # it without waiting for interpreter shutdown.
            print(json.dumps(_shown(listing_document, args), indent=2, sort_keys=True), flush=True)
            return 1 if any(row.get("record_error") is True for row in result) else 0
        elif args.command in ("status", "receipt"):
            # One reader for both spellings, so the receipt command and
            # status --message can't drift in document or exit status.
            message = (args.message_id if args.command == "receipt"
                       else getattr(args, "message", None) or None)
            if message is not None:
                document, code = sessions.receipt(name, message)
                if args.json:
                    # The same receipt the other edition's receipt command
                    # prints, so it carries the same schema. The exit stays
                    # the outcome's, and the document prints itself.
                    document = {**document, "schema": "agentctl-receipt/v1"}
                print(json.dumps(_shown(document, args), indent=2, sort_keys=True))
                return code
            result = sessions.status(name, show_argv=args.show_argv)
            from agentctl.tab_gardening import OFF_WARNING, ordinary_tab_hygiene_status
            hygiene = ordinary_tab_hygiene_status(sessions.registry)
            if hygiene is not None:
                if hygiene["state"] == "off":
                    print(OFF_WARNING, file=sys.stderr)
                result["tab_hygiene"] = hygiene
            if args.json:
                # The row's own schema names the record's storage, and the
                # versioned document's schema has to name the document:
                # this replaces one with the other, and only here. The
                # shared write below still adds any alias the name came
                # through, and _shown still redacts the whole thing.
                result["schema"] = "agentctl-status/v1"
        elif args.command == "send":
            # Every path delivers the prompt opened with its sender header (#609
            # sender-header-mandatory); nothing suppresses it.
            from agentctl import relay as _relay

            _proof = _relay.current_proof()
            _sender = (
                sender_header.Sender(_proof.sender, True)
                if _proof is not None
                else sender_header.resolve_current(sessions.caller_agent())
            )
            text = sender_header.stamp(_text(args) or "", _sender, sender_header.ROUTE)
            if getattr(args, "queue_only", False):
                options["queue_only"] = True
            result = sessions.send_session(name, text, message_id=args.message_id, supersede_key=args.supersede_key, model=args.model, **options)
        elif args.command == "prompts":
            result = sessions.prompts(name)
        elif args.command == "answer":
            result = sessions.prompts(name, option=args.option, text=args.text, answering=True, replace_draft=args.replace_draft, confirm_dangerous=args.confirm_dangerous)
        elif args.command == "read":
            text = sessions.read_session(name, lines=args.lines, output=args.output, since_turn=args.since_turn)
            if args.json:
                print(json.dumps(_shown({
                    "schema": "agentctl-read/v1", "name": name,
                    "output": args.output, "text": text,
                }, args), indent=2, sort_keys=True))
            else:
                sys.stdout.write(text)
            return 0
        elif args.command == "wait":
            result = sessions.wait(name, timeout=args.timeout)
        elif args.command == "drain":
            outcome = sessions.drain(name, **options)
            print(json.dumps(_shown(outcome.document(), args), indent=2, sort_keys=True))
            return _drain_exit(outcome)
        elif args.command == "goal":
            result = sessions.goal(name, _text(args, optional=True), goal_command=_goal_command(args), **options)
        elif args.command == "set-effort":
            raise ValueError("set-effort is implemented only by the Rust edition")
        elif args.command == "set-model":
            raise ValueError("set-model is implemented only by the Rust edition")
        elif args.command == "rename":
            result = sessions.rename(
                name, args.new_name, keep_alias=args.keep_alias,
                bindings=("move" if args.move_bindings
                          else "end" if args.end_bindings else "refuse"),
                bridge_states=args.bridge_state)
            # Unchecked bridges are prominent, not a footnote in the
            # result JSON (#2818 agentctl-rename-binding-guard).
            unchecked = result.get("chat_bindings_unchecked")
            if isinstance(unchecked, list) and unchecked:
                named = [path for path in unchecked if isinstance(path, str)]
                print("agentctl: warning: rename did not check chat bindings in "
                      f"{len(named)} bridge(s): {', '.join(named)}", file=sys.stderr)
        elif args.command == "alias":
            result = (sessions.alias_list() if args.alias_command == "list"
                      else sessions.alias_remove(args.name))
        elif args.command == "revive":
            if args.refresh_profile:
                raise ValueError("--refresh-profile is implemented only by the Rust edition")
            if args.startup_timeout > 300:
                raise ValueError("startup-timeout must be greater than 0 and at most 300 seconds")
            if bool(name) == args.all:
                raise ValueError("revive requires either NAME or --all")
            if args.all and args.expected_token is not None:
                raise ValueError("--expected-token requires NAME, not --all")
            if args.all:
                result = sessions.revive_all(dry_run=args.dry_run, startup_timeout=args.startup_timeout)
                print(json.dumps(_shown(result, args), indent=2, sort_keys=True))
                return 75 if result["blocked"] and not args.dry_run else 0
            result = sessions.revive(name, dry_run=args.dry_run, expected_token=args.expected_token,
                                     startup_timeout=args.startup_timeout)
        elif args.command == "restart":
            if args.switch_profile or args.dry_run or args.expected_token or args.orientation_inspected:
                raise ValueError("harness switch is implemented only by the Rust edition; this edition has no same-pane reuse")
            if args.refresh_profile:
                raise ValueError("--refresh-profile is implemented only by the Rust edition")
            if args.team:
                import os as _os
                caller = _os.environ.get("AGENTCTL_AGENT") or ""
                if not caller:
                    raise ValueError("restart --team needs AGENTCTL_AGENT or a designated coordinator")
                result = sessions.restart_team(caller, when_idle=args.when_idle, wait_timeout=args.wait_idle,
                                               startup_timeout=args.startup_timeout)
            else:
                result = sessions.restart(name, when_idle=args.when_idle, wait_timeout=args.wait_idle,
                                          startup_timeout=args.startup_timeout,
                                          stop_background_tasks=args.stop_background_tasks,
                                          discard_queued_input=args.discard_queued_input)
        elif args.command == "promote":
            result = sessions.promote(name, expected_token=args.expected_token)
        elif args.command == "anchor":
            if (args.deliver_pending or args.cancel_pending) and not args.new_conversation:
                raise ValueError("--deliver-pending and --cancel-pending require --new-conversation")
            if args.new_conversation:
                if not args.replace or not args.session_id:
                    raise ValueError("--new-conversation requires --replace --session-id NEW")
                pending = ("deliver" if args.deliver_pending
                           else "cancel" if args.cancel_pending else "refuse")
                result = sessions.anchor_new_conversation(name, args.session_id, pending)
            else:
                result = sessions.anchor(name, replace=args.replace, session=args.session_id)
        elif args.command == "redact":
            if args.literal is not None:
                print("agentctl: warning: --literal is visible in argv, process listings and shell history; prefer --literal-file or --literal-stdin", file=sys.stderr)
                literal = args.literal
            elif args.literal_file is not None:
                literal = Path(args.literal_file).read_text(encoding="utf-8")
                literal = literal[:-1] if literal.endswith("\n") else literal
            else:
                literal = sys.stdin.read()
                literal = literal[:-1] if literal.endswith("\n") else literal
            result = sessions.redact(name, literal, include_archived=args.include_archived, dry_run=args.dry_run, no_backup=args.no_backup)
        elif args.command == "doctor":
            if args.repair_labels and (args.archived_native_sessions or args.archived_native_sessions_apply or args.show_full_session_ids):
                raise ValueError("--repair-labels cannot be combined with the archived native-session report")
            if args.archived_native_sessions or args.archived_native_sessions_apply or args.show_full_session_ids:
                report = sessions.archived_native_session_backfill(
                    apply=args.archived_native_sessions_apply,
                    show_full=args.show_full_session_ids,
                )
                if args.json:
                    # A different document from the doctor report, so it
                    # doesn't borrow that report's schema.
                    report = {**report,
                              "schema": "agentctl-doctor-archived-native-sessions/v1"}
                print(json.dumps(_shown(report, args), indent=2, sort_keys=True))
                return 0
            report = sessions.doctor(repair_labels=args.repair_labels)
            if args.json:
                report = {**report, "schema": "agentctl-doctor/v1"}
            print(json.dumps(_shown(report, args), indent=2, sort_keys=True))
            return 0 if report["clean"] else 1
        elif args.command == "bind-session":
            result = sessions.bind_session(name, args.session, goal_command=_goal_command(args))
        elif args.command in ("pause", "resume"):
            result = sessions.pause(name, paused=args.command == "pause")
        elif args.command == "attach":
            result = sessions.attach(name)
        elif args.command == "stop":
            recovery_selector = ("--retire-dead-adoption" if args.retire_dead_adoption
                                 else "--retire-dead-native" if args.retire_dead_native
                                 else "--recover-legacy-adoption" if args.recover_legacy_adoption
                                 else None)
            if recovery_selector is not None and (
                args.expected_token is None or args.expected_record_sha256 is None
            ):
                raise ValueError(
                    f"{recovery_selector} requires --expected-token and "
                    "--expected-record-sha256"
                )
            if (recovery_selector is None
                    and args.expected_record_sha256 is not None):
                raise ValueError(
                    "--expected-record-sha256 requires --recover-legacy-adoption, "
                    "--retire-dead-adoption, or --retire-dead-native"
                )
            result = sessions.stop(
                name, expected_token=args.expected_token,
                recover_legacy_adoption=args.recover_legacy_adoption,
                retire_dead_adoption=args.retire_dead_adoption,
                retire_dead_native=args.retire_dead_native,
                expected_record_sha256=args.expected_record_sha256,
                discard_queued_input=args.discard_queued_input,
                keep_slot=args.keep_slot,
            )
        elif args.command in ("reset", "repair"):
            result = sessions.runtime_operation(name, args.command)
        elif args.command == "migrate":
            result = sessions.runtime_operation(name, "migrate", backend=args.backend, mode=args.mode)
        else:
            raise ValueError(f"unsupported command: {args.command}")
        # A name resolved through a rename alias reports the agent it reached
        # and the alias it came through (#1777).
        if sessions.alias_used is not None and isinstance(result, dict):
            if result.get("name") == sessions.alias_used["old"]:
                result["name"] = sessions.alias_used["new"]
            result["alias"] = sessions.alias_used
        print(json.dumps(_shown(result, args), indent=2, sort_keys=True))
        # A restart over a queue nobody could judge isn't a success,
        # even though its result is the record: this edition writes
        # no restart journal for Rust's rerun to finish from, so the
        # harness stays relaunched and the document above carries
        # the error, the pending work and the recovery. Rust fails
        # the same restart at 75 with its journal standing, and a
        # caller reading only the exit code shouldn't get a kinder
        # answer here. A bare revive keeps its zero in both
        # editions, since its drain error rides a result either way.
        if (args.command == "restart" and isinstance(result, dict)
                and result.get("queued_drain_error")):
            return 75
        return 0
    except (AgentPending, AgentPossiblySubmitted) as exc:
        if _json_requested(args):
            # The core reads don't type anything, so one of these reaching
            # here is an ordinary runtime failure to their caller, not the
            # undelivered-prompt document below.
            _print_json_error(args, _shown_error(exc), exc.exit_code)
            return exc.exit_code
        failure = {"outcome": exc.outcome, "message_id": exc.message_id,
            "artifact": exc.artifact, "error": str(exc), "safe_to_retry": safe_to_retry(exc),
            "still_queued": still_queued(exc), "resend": resend_decision(exc)}
        if getattr(args, "name", "") and exc.message_id:
            # The shared undelivered document (#2874): the resolved record
            # agent (never a typed alias), its pane, and its recipient
            # generation marker, beside the receipt command.
            from agentctl import agent as _agent

            resolved = args.name
            pane: object = None
            token: object = None
            try:
                record = sessions._load(args.name)
                resolved = record.name
                pane = record.pane_id
                token = _agent.token_marker(record.token)
            except Exception:
                pass
            failure["agent"] = resolved
            if pane is not None:
                failure["pane"] = pane
            failure["recipient"] = {"agent": resolved, "pane": pane, "token": token}
            # A printed exact command keeps the old spelling (the
            # guide's rule): a prompt or a captured document may
            # reach an older binary than the one that wrote it.
            # The orientation's prose teaches the adv form.
            failure["receipt"] = f"agentctl receipt {resolved} {exc.message_id}"
        print(json.dumps(_shown(failure, args), sort_keys=True))
        if args.command == "stop":
            print(stop_refusal_message(
                exc, prefix="agentctl", registry=args.registry, herdr_bin=args.herdr_bin,
                expected_token=args.expected_token,
                expected_record_sha256=args.expected_record_sha256,
            ), file=sys.stderr)
        return exc.exit_code
    except (ValueError, TypeError, OSError, HerdrRunError) as exc:
        code = exc.exit_code if isinstance(exc, HerdrRunError) else 2
        if args.command == "stop":
            print(stop_refusal_message(
                exc, prefix="agentctl", registry=args.registry, herdr_bin=args.herdr_bin,
                expected_token=args.expected_token,
                expected_record_sha256=args.expected_record_sha256,
            ), file=sys.stderr)
        elif _json_requested(args) and not isinstance(exc, BrokenPipeError):
            # A broken pipe means standard output is what broke, so the
            # failure doesn't get a second document printed to it, as in
            # the other edition. Piping a listing into `head` is an
            # ordinary thing to do.
            _print_json_error(args, _shown_error(exc), code)
        else:
            print(f"agentctl: {_shown_error(exc)}", file=sys.stderr)
        return code


if __name__ == "__main__":
    raise SystemExit(main())
