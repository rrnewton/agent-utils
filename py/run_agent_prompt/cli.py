"""Command line for run-agent-prompt: one prompt, first harness that answers."""

from __future__ import annotations

def _build_commit(env: str) -> str:
    import os as _os, re as _re, subprocess as _sp, sys as _sys
    if not any(len(a.split("=")[0])>2 and "--version".startswith(a.split("=")[0]) for a in _sys.argv[1:]): return "unknown"  # incl. argparse abbreviations (--vers)
    value = _os.environ.get(env, "")
    if _re.fullmatch(r"[0-9a-f]{40}", value): return value
    try:
        d = str(__import__("pathlib").Path(__file__).parent)
        if _sp.run(["git","-C",d,"ls-files","--error-unmatch",__import__("pathlib").Path(__file__).name],capture_output=True,timeout=2).returncode: return "unknown"
        out=_sp.run(["git","-C",d,"rev-parse","HEAD"],capture_output=True,text=True,timeout=2)
        return out.stdout.strip() if _re.fullmatch(r"[0-9a-f]{40}", out.stdout.strip()) else "unknown"
    except Exception: return "unknown"

import argparse
import json
import math
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Sequence
from importlib.resources import files
from pathlib import Path
from typing import TextIO

from run_agent_prompt import __version__
from run_agent_prompt.attempts import (
    EFFORT_LEVELS,
    AttemptResult,
    attempt_claude,
    attempt_codex,
    attempt_muse,
    child_env,
)
from run_agent_prompt.config import Config, Profile, load_config, load_profiles
from run_agent_prompt.process import (
    BackendProcesses,
    TerminationSignal,
    defer_signals_during_cleanup,
    termination_signals_as_exceptions,
)

ALL_HARNESSES = ("muse", "claude", "codex")
ALL_FAILED_EXIT = 69

#: The two bare words that name a guide instead of a prompt run.
_GUIDES = ("quickstart", "userguide")

#: Flags that carry one value. The error prescan skips that value, so a
#: model or a profile spelled ``--json`` (or ``quickstart``) can't ask
#: for a document or blame a guide.
_VALUE_FLAGS = frozenset(
    {
        "--prompt-file",
        "--config",
        "--timeout",
        "--total-timeout",
        "--cwd",
        "--log-file",
        "--profile-file",
        "--profile",
        "--only",
        "--effort",
    }
    | {
        f"--{harness}-{kind}"
        for harness in ALL_HARNESSES
        for kind in ("model", "effort", "command")
    }
)


#: Flags that carry no value. Together with the value flags these are
#: every long option, which is what an abbreviation has to be unique
#: among: ``--prof`` names neither profile flag, exactly as argparse
#: has it.
_BARE_FLAGS = frozenset({"--help", "--version", "--json", "--userguide"})

#: What the error document calls the flags that stand alone.
_FLAG_COMMANDS = {"--help": "help", "--version": "version", "--userguide": "userguide"}


def _long_flag(word: str) -> tuple[str | None, bool]:
    """The long option *word* spells, and whether a value rides on it.

    Argparse accepts any unique prefix, so the scan has to as well:
    knowing only canonical spellings read ``--muse-mod quickstart``
    as a guide beside arguments and ``--muse-mod --json`` as a line
    that had asked for a document, where their exact twins do
    neither. An ambiguous or unknown prefix spells nothing, which is
    also argparse's answer.
    """

    name, separator, _ = word.partition("=")
    if not name.startswith("--") or len(name) <= 2:
        return None, False
    options = _VALUE_FLAGS | _BARE_FLAGS
    if name in options:
        return name, bool(separator)
    candidates = [option for option in options if option.startswith(name)]
    return (candidates[0] if len(candidates) == 1 else None), bool(separator)


def _scan_argv(argv: Sequence[str]) -> tuple[bool, str | None, str | None]:
    """Whether a broken line asked for JSON, what it names, its bare guide.

    Only the exact ``--json`` before ``--`` counts, and a value flag's
    value is skipped -- an abbreviated flag's included -- so
    ``--json=true``, ``--muse-model --json`` and anything behind the
    separator stay text. An abbreviation argparse would accept
    (``--jso``) still works on a line that parses; it just doesn't
    earn a document for a line that doesn't. The name is the first
    guide, ``help`` or ``version`` the line spells, the ``--userguide``
    flag and abbreviated spellings among them, because the prompt run
    itself has no command word and answers null. The bare guide is
    kept apart from that name, since ``--userguide`` alone is a fine
    line while a bare word beside anything else isn't; it counts only
    when nothing else named a command first, so ``--help quickstart``
    stays help's refusal, and only when everything before it is a
    known part of a line. A guide behind an unknown or ambiguous
    option (``--bogus quickstart``, ``--prof quickstart``) or a
    stray word may have been that option's value, so argparse gets
    to name the real problem instead of the guide taking the blame.
    A short cluster starting with ``-h`` names help, since argparse
    parses the ``h`` before it refuses the rest.
    """

    words = list(argv)
    wanted = False
    command: str | None = None
    bare_guide: str | None = None
    known = True
    index = 0
    while index < len(words):
        word = words[index]
        if word == "--":
            break
        flag, attached = _long_flag(word)
        if word == "--json":
            wanted = True
        elif flag in _VALUE_FLAGS:
            if not attached:
                index += 1
        elif flag in _BARE_FLAGS:
            # A value attached to a flag that takes none is already
            # a broken line, even when the flag names itself.
            known = known and not attached
            if command is None and flag in _FLAG_COMMANDS:
                command = _FLAG_COMMANDS[flag]
        elif word.startswith("-h"):
            if command is None:
                command = "help"
        elif known and command is None and word in _GUIDES:
            command = bare_guide = word
        else:
            known = False
        index += 1
    return wanted, command, bare_guide


def _error_document(command: str | None, message: str, exit_code: int) -> None:
    print(
        json.dumps(
            {
                "schema": "run-agent-prompt-error/v1",
                "command": command,
                "error": message,
                "exit_code": exit_code,
            },
            indent=1,
            sort_keys=True,
        )
    )


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    json_argv: Sequence[str] = ()

    def error(self, message: str) -> None:  # type: ignore[override]
        wanted, command, _ = _scan_argv(self.json_argv)
        if wanted:
            _error_document(command, message, 2)
        super().error(message)


def _path(value: str) -> Path:
    """One path flag; an empty value names no file, not the directory."""

    if not value:
        raise argparse.ArgumentTypeError("a path must not be empty")
    return Path(value)


def _text(value: str) -> str:
    """One name or command flag; empty used to mean the default."""

    if not value.strip():
        raise argparse.ArgumentTypeError("a value must not be empty")
    return value


def _load_userguide() -> str:
    """Return the complete embedded operator guide."""

    return (files("run_agent_prompt") / "USER_GUIDE.md").read_text(encoding="utf-8")


def _load_quickstart() -> str:
    """Return the embedded one-screen introduction."""

    return (files("run_agent_prompt") / "QUICKSTART.md").read_text(encoding="utf-8")


def _command(value: str | None, default: str) -> list[str]:
    parsed = shlex.split(value) if value else [default]
    return parsed or [default]


def build_parser(argv: Sequence[str] | None = None) -> argparse.ArgumentParser:
    """Build the run-agent-prompt argument parser."""

    parser = _Parser(
        add_help=False,
        prog="run-agent-prompt",
        description=(
            "Run one judgement-only prompt through the first agent harness "
            "that answers (muse, then claude, then codex); text stdout holds only "
            "its final answer, and --json carries it beside the attempts. Attempts are tool-free or read-confined, individually timed "
            "out, and logged to stderr without prompt or answer text. "
            "There is no adv tier, because one operation beside the guides "
            "hides nothing; no discovery, because a walk up from the current "
            "directory could let a checkout choose the config, profiles or "
            "credentials a judgement uses; and no dry run, because one that "
            "doesn't call a harness can't say whether it will answer, while "
            "one that does spends the tokens a dry run exists to save."
        ),
        epilog=(
            "Examples:\n"
            "  run-agent-prompt quickstart\n"
            "  run-agent-prompt --userguide\n"
            "  run-agent-prompt --prompt-file prompt.txt\n"
            "  cat prompt.txt | run-agent-prompt --timeout 120\n"
            "  run-agent-prompt --only claude --claude-model MODEL --prompt-file p.txt\n"
            "  run-agent-prompt --json --prompt-file prompt.txt\n\n"
            "Exit codes: 0 answered, 2 the line, config, profiles or prompt "
            "refused before any harness ran, 69 every harness failed (the "
            "--json document still carries the attempts, with a null "
            "answer), 129 SIGHUP, 130 SIGINT, 143 SIGTERM (a signal prints "
            "no document; stdout stays empty)."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    if argv is not None:
        parser.json_argv = argv
    parser.add_argument(
        "-h",
        "--help",
        action="store_true",
        help="show this help and exit (it takes no other arguments)",
    )
    parser.add_argument(
        "--version",
        action="store_true",
        help="show the run-agent-prompt version and exit (alone, like the guides)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="print one run-agent-prompt-answer/v1 document on stdout and "
        "nothing else: the winning answer verbatim (null when every "
        "harness failed) beside every attempt's harness, profile, status, "
        "exit, duration, model and effort, which text mode leaves on "
        "stderr for a caller to scrape. A refusal prints a "
        "run-agent-prompt-error/v1 document instead, with the words still "
        "on stderr. The prompt and raw harness output never appear",
    )
    parser.add_argument(
        "--userguide",
        action="store_true",
        help="print the complete embedded operator guide and exit",
    )
    parser.add_argument(
        "--prompt-file",
        type=_path,
        metavar="PATH",
        help="read the prompt from PATH instead of stdin (it never appears in argv)",
    )
    parser.add_argument(
        "--config",
        type=_path,
        metavar="PATH",
        help="config TOML (default: ~/.config/agent-utils/run-agent-prompt.toml)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=300.0,
        metavar="SECONDS",
        help="per-attempt timeout in seconds, finite and positive (default: 300)",
    )
    parser.add_argument(
        "--total-timeout",
        type=float,
        default=900.0,
        metavar="SECONDS",
        help="whole-chain deadline in seconds across attempts, finite and positive (default: 900)",
    )
    parser.add_argument(
        "--cwd",
        type=_path,
        metavar="DIR",
        help="run attempts in DIR instead of a fresh temporary workspace",
    )
    parser.add_argument(
        "--log-file",
        type=_path,
        metavar="PATH",
        help="also append one JSONL record per attempt to PATH (opened before any harness runs, so a bad path cannot lose a paid answer)",
    )
    parser.add_argument(
        "--profile-file",
        type=_path,
        metavar="PATH",
        help="ordered recovery profiles TOML (schema agentctl-recovery-profiles/v1); "
        "its [[profile]] order is the attempt order, replacing the built-in order",
    )
    parser.add_argument(
        "--profile",
        action="append",
        type=_text,
        metavar="NAME",
        help="with --profile-file, try only the named profile (repeatable); "
        "an unknown or disabled name is a usage error",
    )
    parser.add_argument(
        "--only",
        choices=ALL_HARNESSES,
        metavar="HARNESS",
        help="try only this harness (muse, claude, or codex); it refuses beside --profile-file, whose order is authoritative",
    )
    parser.add_argument(
        "--effort",
        type=_text,
        metavar="LEVEL",
        help="shared reasoning effort (default: config value, else low)",
    )
    for harness in ALL_HARNESSES:
        parser.add_argument(
            f"--{harness}-model",
            type=_text,
            metavar="MODEL",
            help=f"model for the {harness} attempt (default: config value, else harness default)",
        )
        parser.add_argument(
            f"--{harness}-effort",
            type=_text,
            metavar="LEVEL",
            help=f"effort for the {harness} attempt, overriding --effort",
        )
        parser.add_argument(
            f"--{harness}-command",
            type=_text,
            metavar="COMMAND",
            help=f"{harness} executable or command line (primarily for testing/wrappers)",
        )
    return parser


def _attempt_line(result: AttemptResult, effort: str) -> str:
    exit_text = "-" if result.exit_code is None else str(result.exit_code)
    return (
        f"run-agent-prompt: harness={result.harness} status={result.status} "
        f"exit={exit_text} duration_s={result.duration_s:.3f} "
        f"model={result.model or 'unknown'} effort={effort}"
    )


def _log_attempt(
    result: AttemptResult,
    effort: str,
    log_file: TextIO | None,
    profile: str | None = None,
) -> dict[str, object]:
    """Log one attempt on stderr and in the JSONL file; return its record.

    The record is what ``--json`` carries beside the answer, without the
    log's ``event`` key, so the two can't drift. The file was opened
    before any harness ran, and a write that still fails here -- a disk
    filling mid-chain -- is named on stderr rather than raised, because
    the attempt is already paid for and its answer is the product.
    """

    line = _attempt_line(result, effort)
    if profile is not None:
        line = line.replace("run-agent-prompt: ", f"run-agent-prompt: profile={profile} ", 1)
    print(line, file=sys.stderr, flush=True)
    record: dict[str, object] = {
        "harness": result.harness,
        "status": result.status,
        "exit": result.exit_code,
        "duration_s": round(result.duration_s, 3),
        "model": result.model,
        "effort": effort,
        "profile": profile,
    }
    if log_file is not None:
        try:
            log_file.write(
                json.dumps({"event": "attempt", **record}, separators=(",", ":")) + "\n"
            )
            log_file.flush()
        except OSError as error:
            print(
                f"run-agent-prompt: could not write the log file: {error}",
                file=sys.stderr,
                flush=True,
            )
    return record


def _close_log(log_file: TextIO | None) -> None:
    """Close the log without letting it have the last word.

    A buffered writer doesn't forget data a failed flush couldn't
    write, so closing a log whose disk filled mid-chain raises the
    same ``OSError`` again. Bare, that discarded a printed answer
    behind a traceback, kept the 69 document from printing at all
    (it prints after the cleanup), and replaced a signal's exit
    code. The failure is named on stderr, like the write's.
    """

    if log_file is None:
        return
    try:
        log_file.close()
    except OSError as error:
        print(
            f"run-agent-prompt: could not close the log file: {error}",
            file=sys.stderr,
            flush=True,
        )


def _open_log(path: Path) -> tuple[TextIO, bool]:
    """Open the log for appending; say whether this call created it.

    A crash or a full disk can leave the last record partial, with
    no newline after it. Appending onto that line glues this run's
    first record to the wreckage and loses both, so a regular file
    that doesn't end in a newline gets one first. A file that can't
    be read back (write-only, say) can't be judged that way, and
    appending to it still works, so it keeps the old behaviour.
    """

    created = not (path.exists() or path.is_symlink())
    partial = False
    if path.is_file():
        try:
            with path.open("rb") as existing:
                existing.seek(0, os.SEEK_END)
                if existing.tell():
                    existing.seek(-1, os.SEEK_END)
                    partial = existing.read(1) != b"\n"
        except OSError:
            partial = False
    path.parent.mkdir(parents=True, exist_ok=True)
    handle = path.open("a", encoding="utf-8")
    if partial:
        try:
            handle.write("\n")
            handle.flush()
        except OSError:
            _close_log(handle)
            raise
    return handle, created


def _discard_created_log(path: Path | None, log_file: TextIO | None, created: bool) -> None:
    """Close the log, and take back an empty one this run created.

    The log has to open before stdin is read, but a prompt that
    turns out empty shouldn't leave a file behind for a chain that
    never ran. Only a file this call created, still empty, goes;
    a log that was already there stays whatever it held.
    """

    _close_log(log_file)
    if path is None or not created:
        return
    try:
        if path.is_file() and path.stat().st_size == 0:
            path.unlink()
    except OSError:
        pass


def _answer_document(answer: str | None, attempts: list[dict[str, object]]) -> None:
    """The whole of stdout under --json: the answer, and who did what."""

    print(
        json.dumps(
            {
                "schema": "run-agent-prompt-answer/v1",
                "answer": answer,
                "attempts": attempts,
            },
            indent=1,
            sort_keys=True,
        )
    )


def _resolve(
    harness: str,
    args: argparse.Namespace,
    config: Config,
) -> tuple[str | None, str]:
    """Model and effort for one harness: flags, then config, then defaults."""

    model = getattr(args, f"{harness}_model") or config.models.get(harness)
    effort = (
        getattr(args, f"{harness}_effort")
        or args.effort
        or config.efforts.get(harness)
        or config.effort
        or "low"
    )
    return model, effort


def main(argv: Sequence[str] | None = None) -> int:
    """Run the fallback chain; print only the winning answer."""

    raw_argv = list(sys.argv[1:] if argv is None else argv)
    if raw_argv == ["quickstart"]:
        sys.stdout.write(_load_quickstart())
        return 0
    if raw_argv == ["userguide"]:
        sys.stdout.write(_load_userguide())
        return 0
    parser = build_parser(raw_argv)
    guide = _scan_argv(raw_argv)[2]
    if guide is not None:
        # The sole-word forms returned above, so anything left spells the
        # guide beside arguments it doesn't take. A value that happens
        # to read "quickstart" never gets here: the scan skipped it.
        parser.error(f"{guide} takes no arguments; the guides are text")
    args = parser.parse_args(raw_argv)
    # Help, the version and the guide flag stand alone. Argparse used to
    # print the first two the moment it met them, so `--help --bogus`
    # succeeded on half a line, while `--userguide` beside a prompt run
    # won over the run after it and ran nothing.
    for name, chosen in (
        ("--help", args.help),
        ("--version", args.version),
        ("--userguide", args.userguide),
    ):
        if chosen and len(raw_argv) != 1:
            parser.error(f"{name} takes no other arguments")
    if args.help:
        parser.print_help()
        raise SystemExit(0)
    if args.version:
        print(
            f"run-agent-prompt {__version__}\n"
            f"commit {_build_commit('RUN_AGENT_PROMPT_SOURCE_COMMIT')}"
        )
        raise SystemExit(0)
    if args.userguide:
        sys.stdout.write(_load_userguide())
        return 0
    # The whole line is judged before the prompt is read, let alone a
    # harness started: stdin shouldn't be consumed by a line that was
    # always going to refuse, and nothing should spend tokens first.
    for name, value in (("--timeout", args.timeout), ("--total-timeout", args.total_timeout)):
        if not math.isfinite(value) or value <= 0:
            parser.error(f"{name} must be finite and positive")
    if args.profile and args.profile_file is None:
        parser.error("--profile needs --profile-file; a name alone selects nothing")
    if args.only and args.profile_file is not None:
        parser.error(
            "--only and --profile-file contradict each other; the profile "
            "file's order is authoritative, so restrict it with --profile"
        )
    commands: dict[str, list[str] | None] = {}
    for harness in ALL_HARNESSES:
        supplied = getattr(args, f"{harness}_command")
        try:
            commands[harness] = _command(supplied, harness) if supplied else None
        except ValueError as error:
            parser.error(f"--{harness}-command isn't a command line: {error}")
        parsed = commands[harness]
        if parsed is not None and not parsed[0].strip():
            # "''" isn't empty as a value, but shlex makes it one empty
            # word, which used to run as a spawn-error attempt at 69 --
            # a sibling harness could spend tokens behind it.
            parser.error(f"--{harness}-command must not be empty")
    if args.cwd is not None and not args.cwd.is_dir():
        parser.error(f"--cwd is not a directory: {args.cwd}")
    try:
        config = load_config(args.config)
    except ValueError as error:
        parser.error(str(error))
    profiles: list[Profile] | None = None
    if args.profile_file is not None:
        try:
            profiles = load_profiles(args.profile_file)
        except ValueError as error:
            parser.error(str(error))
        if args.profile:
            known = {profile.name: profile for profile in profiles}
            selected: list[Profile] = []
            for name in args.profile:
                profile = known.get(name)
                if profile is None or profile.disabled:
                    parser.error(f"profile {name} is unknown or disabled")
                selected.append(profile)
            profiles = selected
        else:
            profiles = [profile for profile in profiles if not profile.disabled]
            if not profiles:
                parser.error("profile file enables no profile")
    prompt: str | None = None
    if args.prompt_file is not None:
        try:
            prompt = args.prompt_file.read_text(encoding="utf-8")
        except (OSError, UnicodeError) as error:
            parser.error(f"could not read prompt file: {error}")
        if not prompt.strip():
            parser.error("prompt is empty")
    # Open the log before the chain, not after its first attempt, and
    # before stdin is consumed. A directory where the file belongs
    # used to raise with the winning answer already in hand; moved
    # only that far, it still emptied a stdin nobody could reread
    # before refusing. A prompt file is read first on purpose, since
    # rereading it costs nothing and a missing one shouldn't create
    # a log, or its parent directories, on the way out.
    log_file: TextIO | None = None
    log_created = False
    if args.log_file is not None:
        try:
            log_file, log_created = _open_log(args.log_file)
        except OSError as error:
            parser.error(f"could not open log file: {error}")
    if prompt is None:
        try:
            prompt = sys.stdin.read()
        except (OSError, UnicodeError) as error:
            _discard_created_log(args.log_file, log_file, log_created)
            parser.error(f"could not read the prompt from stdin: {error}")
        if not prompt.strip():
            _discard_created_log(args.log_file, log_file, log_created)
            parser.error("prompt is empty")
    attempts: list[dict[str, object]] = []

    def record(
        result: AttemptResult, effort: str, profile: str | None = None
    ) -> None:
        attempts.append(_log_attempt(result, effort, log_file, profile))

    if profiles is not None:
        plans: list[tuple[str, Profile | None]] = [(p.harness, p) for p in profiles]
    elif args.only:
        plans = [(args.only, None)]
    else:
        plans = [(harness, None) for harness in ALL_HARNESSES]
    env = child_env()
    deadline = time.monotonic() + args.total_timeout
    processes = BackendProcesses()
    temporary: tempfile.TemporaryDirectory[str] | None = None
    try:
        with termination_signals_as_exceptions():
            blocked_signals = {
                signum
                for signum in (
                    signal.SIGINT,
                    getattr(signal, "SIGTERM", None),
                    getattr(signal, "SIGHUP", None),
                )
                if isinstance(signum, int)
            }
            previous_mask: set[signal.Signals | int] | None = None
            if threading.current_thread() is threading.main_thread():
                previous_mask = signal.pthread_sigmask(
                    signal.SIG_BLOCK, blocked_signals
                )
            try:
                temporary = tempfile.TemporaryDirectory(prefix="run-agent-prompt-")
            finally:
                if previous_mask is not None:
                    signal.pthread_sigmask(signal.SIG_SETMASK, previous_mask)
            scratch = Path(temporary.name)
            seen: dict[str, int] = {}
            for harness, profile in plans:
                # Resolve first, so an attempt the deadline skips still
                # records the model and effort it would have run with
                # rather than the config's guess at a profile's.
                model, effort = _resolve(harness, args, config)
                if profile is not None:
                    if getattr(args, f"{harness}_model") is None and profile.model:
                        model = profile.model
                    if (
                        getattr(args, f"{harness}_effort") is None
                        and args.effort is None
                        and profile.effort
                    ):
                        effort = profile.effort
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    result = AttemptResult(
                        harness, "total-timeout", None, 0.0, model=model
                    )
                    record(result, effort, profile.name if profile else None)
                    continue
                attempt_timeout = (
                    profile.timeout_seconds
                    if profile is not None and profile.timeout_seconds
                    else args.timeout
                )
                # A profile's command wins, as it always did; a command
                # flag is the fallback for profiles that name none.
                command = (
                    [profile.command]
                    if profile is not None and profile.command
                    else commands[harness] or [harness]
                )
                if effort not in EFFORT_LEVELS[harness]:
                    result = AttemptResult(
                        harness, "invalid-effort", None, 0.0, model=model
                    )
                    record(result, effort, profile.name if profile else None)
                    continue
                if shutil.which(command[0], path=env.get("PATH")) is None and not Path(
                    command[0]
                ).is_file():
                    result = AttemptResult(
                        harness, "spawn-error", None, 0.0, model=model
                    )
                    record(result, effort, profile.name if profile else None)
                    continue
                timeout = min(attempt_timeout, remaining)
                # Fresh per attempt, not per harness: two profiles on
                # one harness (or a profile named twice) used to share
                # the workspace, prompt file and last-message file the
                # guide promises are their own.
                count = seen.get(harness, 0) + 1
                seen[harness] = count
                attempt_scratch = scratch / (harness if count == 1 else f"{harness}-{count}")
                workspace = args.cwd or attempt_scratch / "workspace"
                attempt_scratch.mkdir(parents=True, exist_ok=True)
                workspace.mkdir(parents=True, exist_ok=True)
                if harness == "codex" and args.cwd is None:
                    try:
                        subprocess.run(
                            ["git", "init", "--quiet"],
                            cwd=workspace,
                            env=env,
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                            check=False,
                            timeout=min(10.0, timeout),
                        )
                    except (OSError, subprocess.TimeoutExpired):
                        pass
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        result = AttemptResult(
                            harness, "total-timeout", None, 0.0, model=model
                        )
                        record(result, effort, profile.name if profile else None)
                        continue
                    timeout = min(attempt_timeout, remaining)
                if harness == "muse":
                    result = attempt_muse(
                        processes,
                        command,
                        prompt=prompt,
                        prompt_path=attempt_scratch / "prompt.txt",
                        workspace=workspace,
                        model=model,
                        effort=effort,
                        timeout_seconds=timeout,
                        env=env,
                    )
                elif harness == "claude":
                    result = attempt_claude(
                        processes,
                        command,
                        prompt=prompt,
                        workspace=workspace,
                        model=model,
                        effort=effort,
                        timeout_seconds=timeout,
                        env=env,
                    )
                else:
                    result = attempt_codex(
                        processes,
                        command,
                        prompt=prompt,
                        workspace=workspace,
                        last_message_path=attempt_scratch / "codex-last-message.txt",
                        model=model,
                        effort=effort,
                        timeout_seconds=timeout,
                        env=env,
                    )
                record(result, effort, profile.name if profile else None)
                if result.status == "answered" and result.answer is not None:
                    if args.json:
                        _answer_document(result.answer, attempts)
                    else:
                        sys.stdout.write(result.answer)
                        if not result.answer.endswith("\n"):
                            sys.stdout.write("\n")
                    return 0
    except KeyboardInterrupt:
        return 130
    except TerminationSignal as signal_error:
        return 128 + signal_error.signum
    finally:
        with defer_signals_during_cleanup():
            try:
                processes.terminate_all()
            finally:
                # Each half gets its own guard: a cleanup that raises
                # shouldn't skip the close, and neither failure should
                # replace the answer, the 69 or the signal's code.
                if temporary is not None:
                    try:
                        temporary.cleanup()
                    except OSError as error:
                        print(
                            "run-agent-prompt: could not remove the "
                            f"temporary workspace: {error}",
                            file=sys.stderr,
                            flush=True,
                        )
                _close_log(log_file)
    # Every harness failing is the answer the caller asked for, not a
    # refused line, so --json keeps the answer document and its attempts.
    if args.json:
        _answer_document(None, attempts)
    print("run-agent-prompt: every harness failed", file=sys.stderr, flush=True)
    return ALL_FAILED_EXIT


__all__ = ["ALL_FAILED_EXIT", "build_parser", "main"]
