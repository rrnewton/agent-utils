#!/usr/bin/env python3
"""Black-box comparisons of the shared interactive :command:`agentctl` contract.

Each edition runs against its own executable Herdr fixture. Comparisons include
durable identities, queue transitions, human handoff, native goal observation,
and refusal to close an unrelated pane. Optional headless and service adapters
are advertised separately and are not treated as shared capabilities.
"""
from __future__ import annotations

import json
import fcntl
import hashlib
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from typing import cast
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path

from herdr_agent_differential import (
    FIXTURE_HERDR, REPO_ROOT, Harness, Outcome, PairCase, Report, _normalize as _normalize_outcome,
    _command_index, _fixture_identity, _signal_cleaned_tempdir,
    _intended_unowned, _option_values, _printed_token, _queue_snapshot, _revive_interop,
    _state, _submitted,
    SENDER_HEADER,
    _normalize_recovery_text, _record_sha256_shaped, _stop_recovery_arguments,
    guarded_path, host_cli_refusal, init_case_repository, with_case_git, with_case_systemctl,
    without_ambient_executables,
    TIMEOUT_SECONDS, _tree_cpu_seconds, run_tolerant,
)

_COMMON = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
_GOAL_COMMAND = ("--goal-command-json", '["<HERDR>","goal-rpc"]')
_CAPABILITIES = ["send", "status", "read", "wait", "stop", "attach", "pause", "resume",
                 "terminal-snapshot", "drain", "goal", "bind-session"]
_OWNED_CAPABILITIES = [*_CAPABILITIES, "move", "anchor", "rename", "replace", "revive"]
_ADOPTED_CAPABILITIES = [*_CAPABILITIES, "anchor", "rename"]
_SHELL_IDENTITY_FIELDS = {
    "version", "boot_id", "pid", "starttime_ticks",
    "executable_device", "executable_inode",
}


def _redacted(arguments: list[str]) -> list[str]:
    """The human-facing form of one argument vector (#1937): flag names only."""
    shown: list[str] = []
    for token in arguments:
        if token.startswith("-") and token != "-":
            name, separator, _value = token.partition("=")
            shown.append(f"{name}=<set>" if separator else name)
        else:
            shown.append("<set>")
    return shown


def _generated_conversations(value: object) -> set[str]:
    """Only UUIDs selected by the recorded Claude launch, never process boot IDs."""
    if isinstance(value, list):
        return set().union(*(_generated_conversations(item) for item in value))
    if isinstance(value, dict):
        # Status redacts argv values (#1937), so the launch vector no longer
        # corroborates the native session; the asserted native session itself
        # is the recorded conversation. Only UUID-shaped values are generated
        # conversations: a caller-chosen resume id (session-1) stays raw, so
        # contract checks can still compare it literally.
        native = value.get("native_session")
        if (isinstance(native, dict) and native.get("agent") == "claude"
                and native.get("source") == "asserted"
                and isinstance(native.get("value"), str)
                and re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
                                 native["value"]) is not None):
            return {native["value"]}
    return set()


def _normalize(value: object, conversations: set[str] | None = None) -> object:
    if conversations is None:
        conversations = _generated_conversations(value)
    if isinstance(value, str) and value in conversations:
        return "<CONVERSATION_UUID>"
    if isinstance(value, str):
        # The per-registry timer unit hashes the registry path, which
        # differs between the two case roots by construction (#2878),
        # whether it stands alone or is named inside a detail or fix.
        value = re.sub(r"agentctl-tab-hygiene-[0-9a-f]{12}\.(timer|service)",
                       "<TAB_HYGIENE_UNIT>", value)
        # No receipt-spelling normalization (owner 358): agentctl's
        # printed exact commands keep the old spelling in both
        # editions, `agentctl receipt NAME ID`, so the field is
        # compared exactly. The orientation group also runs the
        # taught `adv delivery receipt` form itself.
        # Token markers are minted per start, so a marker embedded in a
        # string (an MCP text payload, a notice) can never agree across
        # roots; presence and marker shape are the parity claim (#2874),
        # and marker correctness itself is pinned per edition. The
        # dead_native_recovery command (#3000) likewise embeds its own
        # root's raw-record digest; see _normalize_recovery_text.
        return _normalize_recovery_text(value)
    if isinstance(value, list):
        return [_normalize(item, conversations) for item in value]
    if isinstance(value, dict):
        # A receipt's two clock readings are each root's own, so the
        # queueing time masks to zero and the deadline compares as
        # its distance from that time (owner 358 review). Scoping
        # this to a receipt-shaped document, rather than to the key
        # names wherever they stand, is what keeps the claim: a
        # wrong pending bound in one edition still shows here, and a
        # queued_at or deadline anywhere else still compares exactly.
        # A null deadline stays null, since an ordering item having
        # none is the claim and not a clock.
        queued = value.get("queued_at")
        clock = (float(queued) if isinstance(queued, (int, float))
                 and not isinstance(queued, bool) else None)
        receipt_clock = (
            isinstance(value.get("message_id"), str)
            and isinstance(value.get("resend"), str)
            and value.get("state") in ("pending", "held", "inflight", "delivered",
                                       "failed", "cancelled", "unknown")
            and clock is not None)
        # `native_session_duplicates` is a Rust-only doctor key (#2124,
        # owner decision 326: no Python parity cycle); it is excluded
        # from the compared form and pinned per edition in the identity
        # group instead.
        return {str(key): ("<TOKEN>" if key == "token"
                          # dead_native_recovery's digest hashes this root's own
                          # record (#3000); its keys, note and command shape are
                          # still compared. A plain record_sha256 stays exact:
                          # the retirement cases assert it against their digest.
                          else "<RECORD_SHA256>"
                          if key == "expected_record_sha256" and _record_sha256_shaped(item)
                          else 0 if key in ("created_at", "captured_at", "until", "expires", "created")
                          # A queued orientation (owner 358) is the first
                          # pending item a start status can carry, and
                          # its queueing time is each root's own clock.
                          else 0 if key in ("oldest_pending_queued_at_millis",
                                            "oldest_pending_age_seconds")
                          and isinstance(item, int)
                          else 0 if key == "queued_at" and receipt_clock
                          else round(item - (clock or 0.0), 6) if key == "deadline"
                          and receipt_clock
                          and isinstance(item, (int, float)) and not isinstance(item, bool)
                          else "<ET>" if key == "until_et"
                          else "<PROCESS_IDENTITY>" if key == "custom_process_identity"
                          # Each edition's fixture runs its own harness process: only its
                          # pid and start time differ, the rest of the identity is compared.
                          else {**item, "pid": "<PID>", "starttime_ticks": "<TICKS>",
                                **({"executable_inode": "<IMAGE_INODE>"}
                                   if value.get("harness") == "muse"
                                   and value.get("adapter") == "herdr-foreign" else {})}
                          if key == "harness_identity" and isinstance(item, dict)
                          else "<HARNESS_PID>" if key == "harness_pid"
                          else "<JOURNAL_ID>" if key == "journal_id"
                          else 0 if key == "renamed_at"
                          else "<ARCHIVE>" if key == "archive"
                          # Native identity diagnostics use edition-specific quote styles.
                          else re.sub(r'"([a-z][a-z0-9-]*)"', r"'\1'", item)
                          if key == "probe_error" and isinstance(item, str) else _normalize(item, conversations))
                for key, item in value.items() if key != "native_session_duplicates"}
    return value


def _valid_foreign_shell_identity(value: object) -> bool:
    """Require the complete cross-edition six-field shell identity schema."""
    if not isinstance(value, dict) or set(value) != _SHELL_IDENTITY_FIELDS:
        return False
    boot_id = value.get("boot_id")
    positive_fields = (
        value.get("pid"), value.get("starttime_ticks"),
        value.get("executable_device"), value.get("executable_inode"),
    )
    return (
        value.get("version") == 1
        and isinstance(boot_id, str)
        and re.fullmatch(
            r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            boot_id,
        ) is not None
        and all(isinstance(item, int) and not isinstance(item, bool) and item > 0
                for item in positive_fields)
    )


def _queue_quiet(root: Path) -> bool:
    """Whether no drain holds this case's worker queue.

    Quiescence is probed from the filesystem: nothing waits in the queue
    inbox or in flight, and the queue delivery lock can be taken without
    blocking. Never a wall-clock judgement.
    """
    queue = root / "registry/agents/worker/queue"
    for stage in ("inbox", "inflight"):
        stage_dir = queue / stage
        if stage_dir.is_dir() and any(stage_dir.iterdir()):
            return False
    delivery_lock = queue / ".delivery.lock"
    if delivery_lock.exists():
        try:
            fd = os.open(delivery_lock, os.O_RDWR)
        except OSError:
            return False
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            return False
        finally:
            os.close(fd)
    return True


def _wait_for_queue_quiescence(case: PairCase, report: Report, label: str) -> None:
    """Wait until both editions' queues are quiet (an event, not a sleep).

    A repeated send issued while the first send's drain still holds the
    queue lock can exhaust the 600 s send deadline and split the editions
    (rc 75 pending vs rc 76 refused) under load; the drain's lock release
    is the event this waits for, bounded by the shared hang guard.
    """
    deadline = time.monotonic() + TIMEOUT_SECONDS
    while time.monotonic() < deadline:
        if all(_queue_quiet(root) for root in (case.python_root, case.rust_root)):
            return
        time.sleep(0.05)
    report.require(label, False, "queue never became quiescent before the repeated send")


def _json(outcome: Outcome) -> object:
    try:
        return _normalize(json.loads(outcome.stdout))
    except (TypeError, ValueError):
        return outcome.stdout


def _paired_agree(python: object, rust: object,
                  same_edition: bool = False) -> bool:
    """Two raw parsed documents agree: `_normalize`'s root-specific
    shape, plus the one intended coordination difference
    `_intended_unowned` asserts. Every paired JSON comparison in
    this file goes through here, so a marker can't diverge in one
    group and pass unexamined in another. A harness running one
    edition on both sides says so, because that pair allows no
    intended difference at all."""
    checked = _intended_unowned(python, rust, same_edition)
    return checked is not None \
        and _normalize(checked[0]) == _normalize(checked[1])


def _parsed(outcome: Outcome) -> object:
    try:
        return json.loads(outcome.stdout)
    except (TypeError, ValueError):
        return outcome.stdout


def _json_agree(python: Outcome, rust: Outcome,
                same_edition: bool = False) -> bool:
    return _paired_agree(_parsed(python), _parsed(rust), same_edition)


#: The permission-bypass flag each harness's ad-hoc fixture starts carry (#1822).
_BYPASS = {
    "codex": "--harness-arg=--yolo",
    "claude": "--harness-arg=--dangerously-skip-permissions",
    "muse": "--harness-arg=--approval-mode=never",
}
_BYPASS_FLAGS = ("--yolo", "--dangerously-bypass-approvals-and-sandbox",
                 "--dangerously-skip-permissions", "bypassPermissions", "--approval-mode=never")


def _with_effort(arguments: Sequence[str]) -> tuple[str, ...]:
    """Declare an effort on a success-expecting `start` (#1216 parity).

    Owner rule 319: effort is always declared, and both editions now
    refuse a start with no profile or --effort effort. Fixture starts
    that expect to launch therefore declare a level every harness
    accepts; refusal-expecting and parse-only starts keep their literal
    arguments (they never reach this helper's callers unchanged).
    The same starts carry the harness's permission-bypass flag (#1822):
    an ad-hoc start without one refuses in both editions.
    """
    args = tuple(arguments)
    # Only a `start` in command position, by the guard's own scan: the word as an agent's
    # name under `adv`, as a value, or as message text isn't a launch to declare an effort on.
    at = _command_index(args)
    if at >= len(args) or args[at] != "start" or "--profile" in args:
        return args
    harness = "codex"
    if "--harness" in args:
        # A Herdr-native kind takes no reasoning effort; declaring one is a
        # refusal in both editions, not a launch.
        harness = args[args.index("--harness") + 1]
        if harness not in ("codex", "claude", "muse"):
            return args
    # Effort and the bypass flag are injected independently: a start that
    # already declares an effort still needs its bypass flag, or both
    # editions refuse it for #1822 before the behaviour under test runs.
    injected: tuple[str, ...] = ()
    if "--effort" not in args and "--reasoning-effort" not in args:
        injected += ("--effort", "medium")
    if not any(flag in argument for argument in args for flag in _BYPASS_FLAGS):
        injected += (_BYPASS[harness],)
    if not injected:
        return args
    return (*args[: at + 2], *injected, *args[at + 2:])


def _pair(harness: Harness, report: Report, case: PairCase, label: str,
          arguments: Sequence[str], expected: int = 0) -> tuple[Outcome, Outcome]:
    python, rust = harness.invoke(case, _with_effort(arguments))
    # Profile drift is deterministic: both editions read the same profile
    # file the fixture wrote before the start, so a drift-only difference
    # is a real disagreement and fails on this first comparison (#1834).
    # The shared hang guard still bounds each invoke itself.
    agree = _json_agree(python, rust, harness.same_edition)
    report.require(label, python.returncode == rust.returncode == expected
                   and agree
                   and (python.stderr == rust.stderr if expected == 0 else True),
                   f"expected rc {expected}; python={python!r} rust={rust!r}")
    if arguments and arguments[0] == "stop" and expected != 0:
        report.require(label + "/recovery-command",
                       all(_stop_recovery_arguments(outcome) is not None for outcome in (python, rust)),
                       f"stop refusal omitted its reason or copyable command: {python!r} {rust!r}")
    return python, rust


def _change(case: PairCase, values: Mapping[str, object]) -> None:
    for root in (case.python_root, case.rust_root):
        state = _state(root)
        state.update(values)
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")


def _submission_count(root: Path, text: str) -> int:
    values = _submitted(root)
    return values.count(text) if isinstance(values, list) else 0


def _fixture_calls(root: Path) -> list[list[str]]:
    """Read the protocol calls recorded by one executable fixture."""
    values = _state(root).get("calls", [])
    if not isinstance(values, list) or any(
        not isinstance(call, list) or any(not isinstance(word, str) for word in call)
        for call in values
    ):
        raise TypeError("fixture calls must be argv arrays")
    return cast(list[list[str]], values)


def _fixture_process_alive(process_id: object) -> bool:
    """Whether a fixture's stand-in process `process_id` still runs (a zombie does not)."""
    if not isinstance(process_id, int):
        return False
    try:
        process_stat = Path(f"/proc/{process_id}/stat").read_text(encoding="utf-8")
    except (FileNotFoundError, ProcessLookupError):
        return False
    close = process_stat.rfind(")")
    return close >= 0 and process_stat[close + 2:].split(maxsplit=1)[0] != "Z"


def _retire_fixture_processes(case: PairCase, report: Report | None = None) -> None:
    """Stop only custom children created by this differential's private Herdr fixtures.

    Exit is awaited, bounded by CPU progress (#1067
    cross-differential-load-aware): pane close must make these fixtures
    exit, so success is the observed exit and the bounds only decide
    failure. The old 2 s budget is now spent as CPU - a fixture still
    burning it is progressing, and load delays its exit slice, not the
    verdict - while a fixture that burns the whole CPU budget without
    exiting, or is still alive at the failure deadline, is stuck, not
    starved. Callers with a `Report` get a labelled check. The
    report-less form stays for `agentctl_nested_records`, which imports
    this helper and is outside this change's files; there a stuck
    fixture still raises rather than passing silently.
    """
    process_ids: list[int] = []
    for root in (case.python_root, case.rust_root):
        state = _state(root)
        for field in ("custom_pid", "retired_custom_pid", "harness_pid"):
            process_id = state.get(field)
            if isinstance(process_id, int) and process_id not in process_ids:
                process_ids.append(process_id)
        subprocess.run(
            [str(root / "fake-herdr"), "pane", "close", _fixture_identity(root)[0]],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
    remaining = list(process_ids)
    deadline = time.monotonic() + TIMEOUT_SECONDS
    burned_cpu = 0.0
    last_cpu: float | None = None
    while remaining and time.monotonic() < deadline:
        remaining = [process_id for process_id in remaining
                     if _fixture_process_alive(process_id)]
        if not remaining:
            break
        cpu_now = 0.0
        sampled = False
        for process_id in remaining:
            measured = _tree_cpu_seconds(process_id)
            if measured is not None:
                cpu_now += measured
                sampled = True
        if sampled:
            if last_cpu is not None and cpu_now > last_cpu:
                burned_cpu += cpu_now - last_cpu
            last_cpu = cpu_now
            if burned_cpu > 2.0:
                break
        time.sleep(0.05)
    remaining = [process_id for process_id in remaining
                 if _fixture_process_alive(process_id)]
    if report is not None:
        if process_ids:
            report.require(
                f"retire/{case.python_root.parent.parent.name}",
                not remaining,
                f"fixture custom processes did not exit: {remaining!r}",
            )
    elif remaining:
        raise AssertionError(f"fixture custom processes did not exit: {remaining!r}")


def _start(harness: Harness, report: Report, case: PairCase, label: str,
           *options: str) -> bool:
    outcomes = _pair(harness, report, case, label,
                     ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *options, *_COMMON))
    return all(outcome.returncode == 0 for outcome in outcomes)


def _listing_entries(stdout: str) -> set[str]:
    """The command names a help listing carries as entries, one `  name  summary` line each.

    Entry lines only, because a summary may well mention a command the listing doesn't offer
    (the watch summary names the services turnover), and a wrapped summary indents under
    itself rather than starting a new name.
    """
    entries = set()
    for line in stdout.splitlines():
        match = re.match(r"  ([a-z][a-z0-9-]*)(?:\s{2,}|$)", line)
        if match is not None:
            entries.add(match.group(1))
    return entries


def _orientation(harness: Harness, report: Report) -> None:
    case = harness.case("primary-orientation")
    _pair(harness, report, case, "primary/version", ("--version",))
    for arguments in ((), ("--help",), ("start", "--help"), ("adopt", "--help"),
                      ("stop", "--help"), ("send", "--help"), ("goal", "--help")):
        for edition, outcome in zip(("python", "rust"), harness.invoke(case, arguments), strict=True):
            report.require(f"primary/help/{arguments}/{edition}",
                           outcome.returncode == 0 and not outcome.stderr and "--registry" in outcome.stdout
                           and ("--message-id" in outcome.stdout if arguments == ("send", "--help") else True)
                           and ("--env" in outcome.stdout if arguments == ("start", "--help") else True)
                           and (all(option in outcome.stdout for option in
                                    ("--pane", "--workspace", "--cwd", "--harness", "--session"))
                                and "muse requires a pinned foreground process" in
                                " ".join(outcome.stdout.lower().split())
                                if arguments == ("adopt", "--help") else True)
                           and (all(option in outcome.stdout for option in (
                               "--recover-legacy-adoption", "--retire-dead-adoption", "--expected-token",
                               "--expected-record-sha256",
                           )) if arguments == ("stop", "--help") else True),
                           f"missing operation help: {outcome!r}")
    for command in ("quickstart", "userguide"):
        for edition, outcome in zip(("python", "rust"), harness.invoke(case, (command,)), strict=True):
            report.require(f"primary/{command}/{edition}", outcome.returncode == 0 and not outcome.stderr
                           and "agentctl start" in outcome.stdout and "agentctl send" in outcome.stdout,
                           f"installed guide has no working lifecycle: {outcome!r}")
    for edition, outcome in zip(("python", "rust"), harness.invoke(case, ("capabilities",)), strict=True):
        value = _json(outcome)
        report.require(f"primary/capabilities/{edition}", outcome.returncode == 0 and isinstance(value, dict)
                       and value.get("interactive") == {"backends": ["herdr"], "harnesses": (
                           # The Rust edition alone has the interactive agy and Pi harnesses.
                           ["codex", "claude", "muse", "agy", "pi"] if edition == "rust"
                           else ["codex", "claude", "muse"])}
                       and value.get("registry") == ".agentctl",
                       f"shared adapter metadata differs: {outcome!r}")
    _pair(harness, report, case, "primary/empty-list", ("list", *_COMMON))
    report.require("primary/empty-list-observational",
                   all(not (root / "registry").exists() for root in (case.python_root, case.rust_root)),
                   "listing an absent registry created persistent state")

    # CLI slice 1 grouped the help, added -C, and versioned --json on the core reads; slice 2
    # (#3351 agentctl-cli-slice2) then moved three of those groups whole under `adv`, with the
    # naming internals and chat administration beside them. Help text isn't compared across
    # editions (the surfaces differ), but each edition groups what's left under the same
    # headings, its bare output is its own --help, `adv` is listed where the moved verbs aren't,
    # and hidden protocol commands stay unlisted.
    headings = ("Work with an agent:", "Look at what's happening:", "Coordinate:",
                "Names and harnesses:", "Learn more:")
    bare = harness.invoke(case, ())
    helped = harness.invoke(case, ("--help",))
    for edition, plain, explicit in zip(("python", "rust"), bare, helped, strict=True):
        positions = [explicit.stdout.find(heading) for heading in headings]
        entries = _listing_entries(explicit.stdout)
        report.require(f"primary/grouped-help/{edition}",
                       plain == explicit and explicit.returncode == 0 and not explicit.stderr
                       and all(position >= 0 for position in positions)
                       and positions == sorted(positions)
                       and "-C" in explicit.stdout and "--registry" in explicit.stdout
                       and "adv" in entries and "chat" in entries
                       and entries.isdisjoint({"prompts", "anchor", "watch", "restore"})
                       and "lean-hook" not in explicit.stdout
                       and "command-guard-hook" not in explicit.stdout,
                       f"top level isn't grouped as promised: {plain!r} {explicit!r}")
    _pair(harness, report, case, "primary/empty-list-json", ("list", "--json", *_COMMON))
    _pair(harness, report, case, "primary/profiles-json", ("profiles", "--cwd", "<ROOT>", "--json"))
    for edition, outcome in zip(("python", "rust"),
                                harness.invoke(case, ("capabilities", "--json")), strict=True):
        value = _json(outcome)
        report.require(f"primary/capabilities-json/{edition}",
                       outcome.returncode == 0 and isinstance(value, dict)
                       and value.get("schema") == "agentctl-capabilities/v1",
                       f"capabilities --json carries no schema: {outcome!r}")
    for root in (case.python_root, case.rust_root):
        (root / "proj" / "inner").mkdir(parents=True)
        (root / "proj" / ".agentctl").mkdir(mode=0o700)
    # -C is a real change of directory before discovery, so a nested start finds the project's
    # registry with no --registry at all; the envelope names the registry that answered.
    _pair(harness, report, case, "primary/chdir-discovers-registry",
          ("-C", "proj/inner", "list", "--json", "--herdr-bin", "<HERDR>"))
    _pair(harness, report, case, "primary/chdir-cumulative",
          ("-C", "proj", "-C", "inner", "list", "--json", "--herdr-bin", "<HERDR>"))
    for edition, outcome in zip(("python", "rust"),
                                harness.invoke(case, ("-C", "missing", "quickstart")), strict=True):
        report.require(f"primary/chdir-missing/{edition}",
                       outcome.returncode == 2 and not outcome.stdout
                       and outcome.stderr == "agentctl: cannot change directory to 'missing': "
                       "No such file or directory\n",
                       f"a bad -C wasn't named with exit 2: {outcome!r}")
    # The change happens before anything else in both editions, as `git -C /nope --help`
    # has it, so a bad directory is named instead of a help page, a version, or a parse
    # error about some later word. Exact bytes, because the editions refuse it in the
    # same sentence.
    for bad_chdir in (("-C", "missing", "--help"), ("--help", "-C", "missing"),
                      ("-C", "missing", "--version"), ("-C", "missing", "list", "--help"),
                      ("-C", "missing", "--bogus", "--herdr-bin", "<HERDR>"),
                      ("-C", "missing", "--registry")):
        for edition, outcome in zip(("python", "rust"), harness.invoke(case, bad_chdir), strict=True):
            report.require(f"primary/chdir-before-parser/{bad_chdir}/{edition}",
                           outcome.returncode == 2 and not outcome.stdout
                           and outcome.stderr == "agentctl: cannot change directory to 'missing': "
                           "No such file or directory\n",
                           f"a bad -C wasn't named before the parser: {outcome!r}")
    # A parse-error stop recovery names the registry discovery chooses from where -C
    # landed, and the Herdr absolute there. The usage prose around it is each parser's
    # own, so the recovery line itself is what's paired.
    for edition, outcome in zip(("python", "rust"), harness.invoke(
            case, ("-C", "proj/inner", "--herdr-bin", "./bin/herdr", "stop", "lane", "--bogus")),
            strict=True):
        report.require(f"primary/chdir-stop-recovery/{edition}",
                       outcome.returncode == 2 and not outcome.stdout
                       and ("Recovery command: agentctl --registry=<ROOT>/proj/.agentctl "
                            "--herdr-bin=<ROOT>/proj/inner/bin/herdr doctor\n") in outcome.stderr,
                       f"the recovery didn't name the discovered registry and Herdr: {outcome!r}")
    for edition, outcome in zip(("python", "rust"), harness.invoke(
            case, ("doctor", "--json", *_COMMON)), strict=True):
        value = _json(outcome)
        report.require(f"primary/doctor-json/{edition}",
                       isinstance(value, dict) and value.get("schema") == "agentctl-doctor/v1",
                       f"doctor --json carries no schema: {outcome!r}")
    # A runtime failure under --json is one error document on stdout beside the same message
    # on stderr. The wording is each edition's own (it already differed), so the shape, the
    # schema and the exit are what's paired here.
    for edition, outcome in zip(("python", "rust"), harness.invoke(
            case, ("status", "ghost", "--json", *_COMMON)), strict=True):
        value = _json(outcome)
        report.require(f"primary/json-error/{edition}",
                       outcome.returncode == 75 and isinstance(value, dict)
                       and value.get("schema") == "agentctl-error/v1"
                       and value.get("command") == "status"
                       and value.get("exit_code") == 75
                       and isinstance(value.get("error"), str) and bool(value["error"])
                       and outcome.stderr.startswith("agentctl: "),
                       f"the failure wasn't one error document: {outcome!r}")
    _adv_orientation(harness, report)
    _agent_orientation(harness, report)


#: Owner 358's orientation, written out whole. These literals are the
#: contract the editions share, so they aren't built from either
#: edition's renderer: a drift in one copy has to fail here rather
#: than agree with itself.
_ORIENTATION_BLANK = (
    "You are an agent managed through agentctl.\n\n"
    "When you stop working on an assignment, open your reply with one of two words. "
    "DONE: means the work is finished and someone can check it. BLOCKED: means you "
    "can't go further, including when you're waiting on a test run, a review or a "
    "decision; say what you're waiting on in the same line. Don't write DONE: for "
    "work that's merely paused, and don't invent other state words. Progress notes "
    "while you're still working need no such line.\n\n"
    "Message other agents with agentctl send, never by typing into their terminal. "
    "Messages to your manager use --queue-only unless you need proof of delivery in "
    "this turn. Where watch-agents runs, send no completion message: your verdict, "
    "reply, and handoff are the report, with the idle episode as backstop. Still "
    "send for a question, or when no watcher runs. A successful send means the "
    "message arrived, not that anyone acted on it; agentctl adv delivery receipt "
    "NAME ID says where a message ended.\n\n"
    "Run agentctl orientation to read this again."
)
_ORIENTATION_WORKER = (
    "You are worker, an agent managed through agentctl.\n\n"
    "When you stop working on an assignment, open your reply with one of two words. "
    "DONE: means the work is finished and someone can check it. BLOCKED: means you "
    "can't go further, including when you're waiting on a test run, a review or a "
    "decision; say what you're waiting on in the same line. Don't write DONE: for "
    "work that's merely paused, and don't invent other state words. Progress notes "
    "while you're still working need no such line.\n\n"
    "Message other agents with agentctl send, never by typing into their terminal. "
    "Messages to your manager use --queue-only unless you need proof of delivery in "
    "this turn. Where watch-agents runs, send no completion message: your verdict, "
    "reply, and handoff are the report, with the idle episode as backstop. Still "
    "send for a question, or when no watcher runs. A successful send means the "
    "message arrived, not that anyone acted on it; agentctl adv delivery receipt "
    "NAME ID says where a message ended.\n\n"
    "Run agentctl orientation to read this again."
)
_ORIENTATION_WORKER_UNDER_LEAD = (
    "You are worker, and you answer to lead through agentctl.\n\n"
    "When you stop working on an assignment, open your reply with one of two words. "
    "DONE: means the work is finished and someone can check it. BLOCKED: means you "
    "can't go further, including when you're waiting on a test run, a review or a "
    "decision; say what you're waiting on in the same line. Don't write DONE: for "
    "work that's merely paused, and don't invent other state words. Progress notes "
    "while you're still working need no such line.\n\n"
    "Message other agents with agentctl send, never by typing into their terminal. "
    "Messages to lead use --queue-only unless you need proof of delivery in "
    "this turn. Where watch-agents runs, send no completion message: your verdict, "
    "reply, and handoff are the report, with the idle episode as backstop. Still "
    "send for a question, or when no watcher runs. A successful send means the "
    "message arrived, not that anyone acted on it; agentctl adv delivery receipt "
    "NAME ID says where a message ended.\n\n"
    "Run agentctl orientation to read this again."
)
_ORIENTATION_CUSTOM = (
    "You are an agent managed through agentctl.\n\n"
    "When you stop working on an assignment, open your reply with one of two words. "
    "FINISHED: means the work is finished and someone can check it. STUCK: means "
    "you can't go further, including when you're waiting on a test run, a review "
    "or a decision; say what you're waiting on in the same line. Don't write "
    "FINISHED: for work that's merely paused, and don't invent other state words. "
    "Progress notes while you're still working need no such line.\n\n"
    "Message other agents with agentctl send, never by typing into their terminal. "
    "Messages to your manager use --queue-only unless you need proof of delivery in "
    "this turn. Where watch-agents runs, send no completion message: your verdict, "
    "reply, and handoff are the report, with the idle episode as backstop. Still "
    "send for a question, or when no watcher runs. A successful send means the "
    "message arrived, not that anyone acted on it; agentctl adv delivery receipt "
    "NAME ID says where a message ended.\n\n"
    "Run agentctl orientation to read this again."
)


def _queue_texts(root: Path, name: str, lane: str) -> list[object]:
    queue = root / "registry/agents" / name / "queue" / lane
    return [json.loads(path.read_text(encoding="utf-8")).get("text")
            for path in sorted(queue.glob("*.json"))] if queue.exists() else []


def _agent_orientation(harness: Harness, report: Report) -> None:
    """Owner 358: one orientation per fresh conversation, in the same bytes.

    The command answers blanks where nobody called it, a fresh brief
    carries the text above the caller's own words, and resumed,
    briefless and ordinary traffic never repeats it. A slash brief
    stays bare with the orientation queued behind it. Turn-runner,
    headless-wrapper and cloud starts aren't shared capabilities
    here, so each edition pins those paths in its own tests; the
    local text they render is what's compared whole.
    """
    quiet = {"empty_environment": ["AGENTCTL_AGENT"]}
    case = harness.case("primary-agent-orientation", state=quiet)
    outcomes = harness.invoke(case, ("orientation", *_COMMON))
    report.require(
        "primary/orientation/blanks",
        outcomes[0] == outcomes[1]
        and all(outcome.returncode == 0 and not outcome.stderr
                and outcome.stdout == _ORIENTATION_BLANK + "\n" for outcome in outcomes)
        and all(not (root / "registry").exists()
                for root in (case.python_root, case.rust_root)),
        f"an unknown caller didn't get the blank text, or a registry appeared: {outcomes!r}")
    # The registry's own verdict words, read from the same settings key.
    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        registry.mkdir(mode=0o700)
        (registry / "settings.json").write_text(
            '{"done_markers": ["FINISHED:", "STUCK:"]}', encoding="utf-8")
        os.chmod(registry / "settings.json", 0o600)
    outcomes = harness.invoke(case, ("orientation", *_COMMON))
    report.require(
        "primary/orientation/custom-markers",
        outcomes[0] == outcomes[1]
        and all(outcome.returncode == 0 and not outcome.stderr
                and outcome.stdout == _ORIENTATION_CUSTOM + "\n" for outcome in outcomes),
        f"the settings words didn't reach the command in both editions: {outcomes!r}")
    for root in (case.python_root, case.rust_root):
        (root / "registry/settings.json").unlink()

    # A designated lead names the manager in both editions, even
    # though only one of them records the edge. The lead starts
    # without a brief, so the worker's brief is the only input.
    outcomes = _pair(harness, report, case, "primary/orientation/start-lead", (
        "start", "lead", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "claude", "--resume", "session-lead", *_COMMON))
    if all(outcome.returncode == 0 for outcome in outcomes):
        report.require(
            "primary/orientation/briefless-sends-nothing",
            all(_state(root).get("submitted") == []
                for root in (case.python_root, case.rust_root)),
            "a start with no brief woke a turn just to teach")
        for root in (case.python_root, case.rust_root):
            registry = root / "registry"
            lead = json.loads((registry / "agents/lead/agent.json")
                              .read_text(encoding="utf-8"))
            # The fixture models one pane, so the lead's record moves
            # to a cloned pane before the worker takes the real one,
            # exactly as the ordering fleet is cloned.
            lead.update({"pane_id": "w1:p100", "tab_id": "w1:t100",
                         "terminal_id": None})
            (registry / "agents/lead/agent.json").write_text(
                json.dumps(lead), encoding="utf-8")
            os.chmod(registry / "agents/lead/agent.json", 0o600)
            (registry / "coordinator.json").write_text(json.dumps({
                "schema": "agentctl-coordinator/v1", "name": "lead",
                "token": lead["token"], "set_at": 0,
            }), encoding="utf-8")
            os.chmod(registry / "coordinator.json", 0o600)
        brief = "# Review the parser\nDetails follow"
        started = harness.invoke(case, _with_effort((
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--brief", brief, *_COMMON)))
        typed = [_state(root).get("submitted")
                 for root in (case.python_root, case.rust_root)]
        expected = _ORIENTATION_WORKER_UNDER_LEAD + "\n\n" + brief
        report.require(
            "primary/orientation/fresh-brief",
            all(outcome.returncode == 0 for outcome in started)
            and typed[0] == typed[1] == [expected]
            and all(_queue_texts(root, "worker", "processed") == [expected]
                    for root in (case.python_root, case.rust_root))
            and all(isinstance(_json(outcome), dict)
                    and cast(dict[str, object], _json(outcome)).get("purpose")
                    == "Review the parser" for outcome in started),
            f"the fresh brief, its queue copy or its purpose diverged: {typed!r} {started!r}")
        _pair(harness, report, case, "primary/orientation/send", (
            "send", "worker", "one more thing", "--message-id", "later", *_COMMON))
        report.require(
            "primary/orientation/send-no-repeat",
            all(_submitted(root) == [expected, "one more thing"]
                for root in (case.python_root, case.rust_root)),
            "an ordinary send repeated the orientation")
        # The receipt spelling the orientation teaches, real in both
        # editions and identical to status --message within each one.
        _pair(harness, report, case, "primary/orientation/queue-only", (
            "send", "worker", "parked", "--message-id", "parked-1",
            "--queue-only", *_COMMON))
        # Both spellings through _pair, so the editions' whole
        # documents compare (only the two clock readings are masked)
        # rather than each edition merely agreeing with itself.
        receipts = _pair(harness, report, case, "primary/orientation/receipt-editions", (
            "adv", "delivery", "receipt", "worker", "parked-1", *_COMMON), 75)
        statuses = harness.invoke(case, (
            "status", "worker", "--message", "parked-1", *_COMMON))
        report.require(
            "primary/orientation/receipt",
            receipts == statuses
            and all(outcome.returncode == 75 and not outcome.stderr
                    and isinstance(_json(outcome), dict)
                    and cast(dict[str, object], _json(outcome)).get("state") == "pending"
                    and cast(dict[str, object], _json(outcome)).get("agent") == "worker"
                    for outcome in receipts),
            f"adv delivery receipt isn't the status --message reader: {receipts!r}")
        report.require(
            "primary/orientation/receipt-deadline-bound",
            all(isinstance(raw := json.loads(outcome.stdout), dict)
                and abs((raw["deadline"] - raw["queued_at"]) - 6 * 3600) < 1
                for outcome in receipts),
            f"a pending receipt's deadline isn't its queueing time plus the bound: {receipts!r}")
        _pair(harness, report, case, "primary/orientation/receipt-never-sent", (
            "adv", "delivery", "receipt", "worker", "never-sent", *_COMMON), 1)
        versioned = _pair(harness, report, case, "primary/orientation/receipt-json-editions", (
            "adv", "delivery", "receipt", "worker", "never-sent", "--json", *_COMMON), 1)
        report.require(
            "primary/orientation/receipt-json",
            all(outcome.returncode == 1 and not outcome.stderr
                and isinstance(_json(outcome), dict)
                and cast(dict[str, object], _json(outcome)).get("schema")
                == "agentctl-receipt/v1"
                and cast(dict[str, object], _json(outcome)).get("state") == "unknown"
                for outcome in versioned),
            f"the versioned receipt diverged: {versioned!r}")

    resumed = harness.case("primary-agent-orientation-resumed", state=quiet)
    _pair(harness, report, resumed, "primary/orientation/resumed-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--resume", "11111111-1111-4111-8111-111111111111",
        "--brief", "carry on", *_COMMON))
    report.require(
        "primary/orientation/resumed-bare",
        all(_state(root).get("submitted") == ["carry on"]
            and _queue_texts(root, "worker", "inbox") == []
            for root in (resumed.python_root, resumed.rust_root)),
        "a resumed conversation was taught again")

    # Owner 358 review: a raw selector without --resume launches the
    # old conversation in both editions, so it teaches nothing either.
    raw = harness.case("primary-agent-orientation-raw-resume", state=quiet)
    _pair(harness, report, raw, "primary/orientation/raw-resume-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness-arg=resume", "--harness-arg=raw-conversation",
        "--brief", "carry on", *_COMMON))
    report.require(
        "primary/orientation/raw-resume-bare",
        all(_state(root).get("submitted") == ["carry on"]
            and _queue_texts(root, "worker", "inbox") == []
            for root in (raw.python_root, raw.rust_root)),
        "a conversation resumed through raw arguments was taught again")

    slashed = harness.case("primary-agent-orientation-slash", state=quiet)
    _pair(harness, report, slashed, "primary/orientation/slash-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--brief", "/compact", *_COMMON))
    report.require(
        "primary/orientation/slash-separate",
        all(_state(root).get("submitted") == ["/compact"]
            and _queue_texts(root, "worker", "inbox") == [_ORIENTATION_WORKER]
            for root in (slashed.python_root, slashed.rust_root)),
        "a slash brief didn't travel bare with the orientation behind it")

    headed = harness.case("primary-agent-orientation-headed", state=quiet)
    brief = ("[from coord-hand via agentctl \u00b7 reply: agentctl send coord-hand]\n"
             "Review the parser change\n")
    _pair(harness, report, headed, "primary/orientation/headed-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--brief", brief, *_COMMON))
    def _senders(root: Path) -> list[object]:
        queue = root / "registry/agents/worker/queue/processed"
        return [json.loads(path.read_text(encoding="utf-8")).get("sender_agent")
                for path in sorted(queue.glob("*.json"))] if queue.exists() else []
    report.require(
        "primary/orientation/headed-sender",
        all(_state(root).get("submitted") == [_ORIENTATION_WORKER + "\n\n" + brief]
            and _senders(root) == ["coord-hand"]
            for root in (headed.python_root, headed.rust_root)),
        "a hand-written brief header lost its sender stamp under the orientation")

    # The pane refuses the slash, which is where ordering used to
    # invert: the start fails pending with both items durable, an
    # ordinary follow-up still passes the slash, and only the slash's
    # own teaching waits. An always-ready fixture can't see any of it.
    pending = harness.case("primary-agent-orientation-pending",
                           state={**quiet, "status": "working"})
    _pair(harness, report, pending, "primary/orientation/pending-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--brief", "/compact", "--ready-timeout", "0", *_COMMON), 75)

    def _pair_documents(root: Path) -> dict[str, dict[str, object]]:
        queue = root / "registry/agents/worker/queue/inbox"
        return {str(document["id"]): document for document in
                (json.loads(path.read_text(encoding="utf-8"))
                 for path in queue.glob("*.json"))} if queue.exists() else {}

    def _standing(root: Path) -> bool:
        documents = _pair_documents(root)
        briefs = [key for key in documents if key.startswith("brief-")]
        taught = [key for key in documents if key.startswith("orientation-")]
        if len(documents) != 2 or len(briefs) != 1 or len(taught) != 1:
            return False
        return (briefs[0].removeprefix("brief-") == taught[0].removeprefix("orientation-")
                and documents[briefs[0]].get("text") == "/compact"
                and documents[taught[0]].get("text") == _ORIENTATION_WORKER
                and documents[taught[0]].get("delivery_order")
                == {"kind": "after", "id": briefs[0]}
                and "sender_agent" not in documents[taught[0]]
                and _state(root).get("submitted") == [])

    report.require(
        "primary/orientation/pending-pair-durable",
        all(_standing(root) for root in (pending.python_root, pending.rust_root)),
        "a slash brief left pending didn't keep its ordered teaching beside it")
    # The queues themselves compare whole, identifiers and clocks aside.
    report.require(
        "primary/orientation/pending-queue-identical",
        _queue_snapshot(pending.python_root, "registry/agents/worker/queue")
        == _queue_snapshot(pending.rust_root, "registry/agents/worker/queue"),
        "the pending pair's queue documents diverged across editions")
    # A held receipt in each edition, under that root's own identifier.
    held = []
    for command, root in ((harness.python, pending.python_root),
                          (harness.rust, pending.rust_root)):
        taught = next(key for key in _pair_documents(root)
                      if key.startswith("orientation-"))
        held.append(harness._invoke_one(command, root, (
            "adv", "delivery", "receipt", "worker", taught, *_COMMON)))
    report.require(
        "primary/orientation/receipt-held",
        all(outcome.returncode == 75 for outcome in held)
        and _json(held[0]) == _json(held[1])
        and isinstance(_json(held[0]), dict)
        and cast(dict[str, object], _json(held[0])).get("state") == "held"
        and cast(dict[str, object], _json(held[0])).get("deadline") is None
        and "held by delivery order" in str(
            cast(dict[str, object], _json(held[0])).get("reason")),
        f"the held receipts diverged: {held!r}")
    _pair(harness, report, pending, "primary/orientation/pending-followup", (
        "send", "worker", "meanwhile, check the logs", "--message-id", "followup-1",
        "--queue-only", *_COMMON))
    drained = harness.invoke(pending, ("drain", "worker", "--ready-timeout", "0", *_COMMON))
    report.require(
        "primary/orientation/pending-ordinary-passes",
        all(outcome.returncode == 75 for outcome in drained)
        and all(_submitted(root) == ["meanwhile, check the logs"]
                and len(_pair_documents(root)) == 2
                for root in (pending.python_root, pending.rust_root)),
        f"ordinary work didn't pass alone, or the teaching jumped the slash: {drained!r}")
    _change(pending, {"status": "idle", "screen": ""})
    _pair(harness, report, pending, "primary/orientation/pending-drain", (
        "drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/pending-order",
        all(_submitted(root) == ["meanwhile, check the logs", "/compact",
                                 _ORIENTATION_WORKER]
            for root in (pending.python_root, pending.rust_root)),
        "the slash didn't type before its own orientation")

    # The barrier half, where the editions actually diverged: a teaching
    # at the attempt bound beside carried work. Rust filed it and drained
    # the backlog untaught in the same drain, while Python kept it pending
    # and held. Now both file it, both keep holding, and an operator's
    # cancel — the Rust edition's verb, run in both roots as the lanes
    # case does — is what releases the queue.
    barrier = harness.case("primary-agent-orientation-barrier", state=quiet)
    _pair(harness, report, barrier, "primary/orientation/barrier-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--resume", "session-barrier", *_COMMON))
    _pair(harness, report, barrier, "primary/orientation/barrier-carried", (
        "send", "worker", "carried work", "--message-id", "old-1",
        "--queue-only", *_COMMON))
    for root in (barrier.python_root, barrier.rust_root):
        inbox = root / "registry/agents/worker/queue/inbox"
        # Ancient carried work: cancelling the barrier below must
        # release it, not expire it at the next drain, because the
        # drain that filed the teaching stamped its exemption.
        carried = json.loads((inbox / "old-1.json").read_text(encoding="utf-8"))
        carried["queued_at"] = 1700000000.0
        (inbox / "old-1.json").write_text(json.dumps(carried), encoding="utf-8")
        for identifier, text, sequence, attempts in (
                ("teach-1", "the teaching", 0, 3), ("notice-1", "the fresh notice", 1, 0)):
            (inbox / f"{identifier}.json").write_text(json.dumps({
                "id": identifier, "text": text, "queued_at": 2000000000.0,
                "delivery_attempts": attempts,
                "delivery_order": {"kind": "barrier", "sequence": sequence},
            }), encoding="utf-8")
            os.chmod(inbox / f"{identifier}.json", 0o600)
    drained = harness.invoke(barrier, ("drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/barrier-filed-and-holding",
        # 76, not the remainder's 75: a quarantine outranks what it
        # left held, in both editions (#3091).
        all(outcome.returncode == 76 for outcome in drained)
        and all(_submitted(root) == []
                and (root / "registry/agents/worker/queue/failed/teach-1.json").is_file()
                and (root / "registry/agents/worker/queue/inbox/old-1.json").is_file()
                for root in (barrier.python_root, barrier.rust_root)),
        f"a barrier at the attempt bound didn't file and hold in both: {drained!r}")
    report.require(
        "primary/orientation/barrier-queue-identical",
        _queue_snapshot(barrier.python_root, "registry/agents/worker/queue")
        == _queue_snapshot(barrier.rust_root, "registry/agents/worker/queue"),
        "the failed barrier's queue documents diverged across editions")
    barrier_held = _pair(harness, report, barrier, "primary/orientation/barrier-receipt", (
        "adv", "delivery", "receipt", "worker", "old-1", *_COMMON), 75)
    report.require(
        "primary/orientation/barrier-receipt-held",
        all(isinstance(_json(outcome), dict)
            and cast(dict[str, object], _json(outcome)).get("state") == "held"
            and cast(dict[str, object], _json(outcome)).get("deadline") is None
            and "filed failed and keeps holding" in str(
                cast(dict[str, object], _json(outcome)).get("reason"))
            for outcome in barrier_held),
        f"the held receipts behind a failed barrier diverged: {barrier_held!r}")
    _pair(harness, report, barrier, "primary/orientation/barrier-failed-receipt", (
        "adv", "delivery", "receipt", "worker", "teach-1", *_COMMON), 76)
    cancels = tuple(
        harness._invoke_one(harness.rust, root, (
            "cancel", "worker", "teach-1", "--reason", "operator said go", *_COMMON))
        for root in (barrier.python_root, barrier.rust_root))
    report.require(
        "primary/orientation/barrier-cancel",
        all(outcome.returncode == 0 and isinstance(_json(outcome), dict)
            and cast(dict[str, object], _json(outcome)).get("outcome") == "set_aside"
            for outcome in cancels),
        f"cancelling a failed barrier didn't release it: {cancels!r}")
    _pair(harness, report, barrier, "primary/orientation/barrier-drain-after-cancel", (
        "drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/barrier-released-order",
        all(_submitted(root) == ["the fresh notice", "carried work"]
            for root in (barrier.python_root, barrier.rust_root)),
        "the queue didn't go in order once the operator cancelled the barrier")

    # Duplicate filing copies an older queue already holds: a claim
    # beside failed/ and an archive used to kill every drain on the
    # same refused destination. Both editions consolidate the set,
    # keep holding, and release on the operator's cancel.
    duplicate = harness.case("primary-agent-orientation-duplicate", state=quiet)
    _pair(harness, report, duplicate, "primary/orientation/duplicate-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--resume", "session-duplicate", *_COMMON))
    _pair(harness, report, duplicate, "primary/orientation/duplicate-carried", (
        "send", "worker", "carried work", "--message-id", "old-1",
        "--queue-only", *_COMMON))
    for root in (duplicate.python_root, duplicate.rust_root):
        queue = root / "registry/agents/worker/queue"
        carried = json.loads((queue / "inbox/old-1.json").read_text(encoding="utf-8"))
        carried["queued_at"] = 1700000000.0
        (queue / "inbox/old-1.json").write_text(json.dumps(carried), encoding="utf-8")
        teaching = {
            "id": "teach-1", "text": "the teaching", "queued_at": 2000000000.0,
            "delivery_attempts": 3, "possibly_submitted": True,
            "delivery_error": "out_of_attempts: it will not be retried",
            "reached_target": "unproven", "reached_pane": "yes", "delivery_pane": "w1:p1",
            "delivery_order": {"kind": "barrier", "sequence": 0}}
        for lane in ("failed", "failed-archive-2026-12-16", "inflight"):
            (queue / lane).mkdir(mode=0o700, parents=True, exist_ok=True)
            document = {**teaching, "paste_written_at": 2.0} if lane == "inflight" else teaching
            (queue / lane / "teach-1.json").write_text(
                json.dumps(document), encoding="utf-8")
            os.chmod(queue / lane / "teach-1.json", 0o600)
    drained = harness.invoke(duplicate, ("drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/duplicate-recovered",
        all(outcome.returncode in (75, 76) for outcome in drained)
        and all(_submitted(root) == []
                and sorted(path.parent.name for path in
                           (root / "registry/agents/worker/queue").glob("*/teach-1.json"))
                == ["failed"]
                for root in (duplicate.python_root, duplicate.rust_root)),
        f"a claim beside every filing copy didn't consolidate: {drained!r}")
    _pair(harness, report, duplicate, "primary/orientation/duplicate-receipt", (
        "adv", "delivery", "receipt", "worker", "teach-1", *_COMMON), 76)
    cancels = tuple(
        harness._invoke_one(harness.rust, root, (
            "cancel", "worker", "teach-1", "--reason", "operator said go", *_COMMON))
        for root in (duplicate.python_root, duplicate.rust_root))
    report.require(
        "primary/orientation/duplicate-cancel",
        all(outcome.returncode == 0 for outcome in cancels),
        f"cancelling the consolidated barrier didn't release it: {cancels!r}")
    _pair(harness, report, duplicate, "primary/orientation/duplicate-drain", (
        "drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/duplicate-released",
        all(_submitted(root) == ["carried work"]
            for root in (duplicate.python_root, duplicate.rust_root)),
        "the carried work didn't drain once the operator cancelled the barrier")

    # Legacy unstamped work: receipts ask expiry's settled-barrier
    # question in both editions, in flight included, and an
    # attempt-bound filing invites proof rather than a requeue.
    legacy = harness.case("primary-agent-orientation-legacy-receipt", state=quiet)
    _pair(harness, report, legacy, "primary/orientation/legacy-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--resume", "session-legacy", *_COMMON))
    for root in (legacy.python_root, legacy.rust_root):
        queue = root / "registry/agents/worker/queue"
        for lane in ("inbox", "inflight", "processed", "failed"):
            (queue / lane).mkdir(mode=0o700, parents=True, exist_ok=True)
        plants = (
            ("processed", "teach-1", {"queued_at": 900.0, "confirmed_at": 5000.0,
                                      "delivery_order": {"kind": "barrier", "sequence": 0}}),
            ("inbox", "legacy-1", {"queued_at": 1000.0}),
            ("inbox", "later-1", {"queued_at": 6000.0}),
            ("inflight", "claimed-legacy", {"queued_at": 1000.0}),
            ("inflight", "claimed-stamped",
             {"queued_at": 6000.0, "delivery_order_held_at": 6500.0}),
            ("failed", "bound-1",
             {"queued_at": 6000.0, "delivery_attempts": 3,
              "possibly_submitted": True,
              "delivery_error": "out_of_attempts: it will not be retried",
              "reached_target": "unproven", "reached_pane": "yes"}),
        )
        for lane, identifier, fields in plants:
            (queue / lane / f"{identifier}.json").write_text(json.dumps({
                "id": identifier, "text": "work", "delivery_attempts": 0, **fields}),
                encoding="utf-8")
            os.chmod(queue / lane / f"{identifier}.json", 0o600)
    for identifier, code in (("legacy-1", 75), ("later-1", 75),
                             ("claimed-legacy", 75), ("claimed-stamped", 75),
                             ("bound-1", 76)):
        outcomes = _pair(
            harness, report, legacy, f"primary/orientation/legacy-{identifier}", (
                "adv", "delivery", "receipt", "worker", identifier, *_COMMON), code)
        report.require(
            f"primary/orientation/legacy-{identifier}-honest",
            all(isinstance(_json(outcome), dict) for outcome in outcomes)
            and (cast(dict[str, object], _json(outcomes[0])).get("deadline") is not None)
            == (identifier == "later-1")
            and (identifier != "bound-1" or "never requeue it" in str(
                cast(dict[str, object], _json(outcomes[0])).get("resend"))),
            f"the {identifier} receipt promised the wrong ending: {outcomes!r}")

    # A tab after the command is still a command in both editions.
    tabbed = harness.case("primary-agent-orientation-tab", state=quiet)
    _pair(harness, report, tabbed, "primary/orientation/tab-start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--brief", "/goal\tfix the parser", *_COMMON))
    report.require(
        "primary/orientation/tab-goal-bare",
        all(_state(root).get("submitted") == ["/goal\tfix the parser"]
            and _queue_texts(root, "worker", "inbox") == [_ORIENTATION_WORKER]
            for root in (tabbed.python_root, tabbed.rust_root)),
        "prose above a tab goal turned a working goal into ordinary text")
    _queue_duplicates(harness, report)


def _queue_duplicates(harness: Harness, report: Report) -> None:
    """Queue4: a claim, a resend and recovery judge every copy of an id.

    Each case plants the same documents in both roots, so `_pair`
    compares the whole result document — a hold the editions word
    differently shows up at once — and the queue snapshot compares
    what survived. The two-inbox shape can't be a pair, since Python
    refuses that lane, so it lives in `_queue_lanes` instead.
    """
    quiet = {"empty_environment": ["AGENTCTL_AGENT"]}
    now = time.time()
    archive = "failed-archive-2026-12-16"
    barrier_order: dict[str, object] = {"delivery_order": {"kind": "barrier", "sequence": 0}}

    def plant(root: Path, lane: str, identifier: str = "teach-1",
              text: str = "the teaching", extra: Mapping[str, object] | None = None,
              **fields: object) -> None:
        directory = root / "registry/agents/worker/queue" / lane
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        path = directory / f"{identifier}.json"
        path.write_text(json.dumps({
            "id": identifier, "text": text, "queued_at": now - 60,
            "delivery_attempts": 0, **(extra or {}), **fields}), encoding="utf-8")
        os.chmod(path, 0o600)

    def unsafe(**fields: object) -> dict[str, object]:
        return {"delivery_attempts": 1, "possibly_submitted": True,
                "typing_began": True, "paste_written_at": 2.0,
                "delivery_error": "it may have been submitted",
                "reached_target": "unproven", "reached_pane": "yes", **fields}

    def fresh(label: str) -> PairCase:
        case = harness.case(f"primary-agent-orientation-duplicates-{label}", state=quiet)
        _pair(harness, report, case, f"primary/orientation/duplicates-{label}-start", (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--resume", f"session-{label}", *_COMMON))
        return case

    def roots(case: PairCase) -> tuple[Path, Path]:
        return case.python_root, case.rust_root

    def carried(root: Path) -> None:
        plant(root, "inbox", "old-1", "carried work", queued_at=now - 3600)

    def lanes(root: Path, identifier: str = "teach-1") -> list[str]:
        queue = root / "registry/agents/worker/queue"
        return sorted(path.parent.name for path in queue.glob(f"*/{identifier}.json"))

    def document(outcome: Outcome) -> dict[str, object]:
        value = _json(outcome)
        return cast(dict[str, object], value) if isinstance(value, dict) else {}

    def stored(root: Path, lane: str, identifier: str = "teach-1") -> dict[str, object]:
        path = root / f"registry/agents/worker/queue/{lane}/{identifier}.json"
        return cast(dict[str, object], json.loads(path.read_text(encoding="utf-8"))) \
            if path.is_file() else {}

    def identical(case: PairCase, label: str) -> None:
        report.require(
            f"primary/orientation/duplicates-{label}-queue-identical",
            _queue_snapshot(case.python_root, "registry/agents/worker/queue")
            == _queue_snapshot(case.rust_root, "registry/agents/worker/queue"),
            "the duplicate sets settled into different queue documents")

    def receipt(case: PairCase, label: str, code: int, state: str) -> None:
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-receipt", (
                             "adv", "delivery", "receipt", "worker", "teach-1",
                             *_COMMON), code)
        report.require(
            f"primary/orientation/duplicates-{label}-receipt-state",
            all(document(outcome).get("state") == state for outcome in outcomes),
            f"the receipt didn't read the whole set as {state}: {outcomes!r}")

    # A processed record settles its pending duplicate, barrier and
    # ordinary alike: the teaching never types again, the work around
    # it goes in the same drain, and the result counts both.
    for label, order in (("processed-barrier", barrier_order),
                         ("processed-ordinary", {})):
        case = fresh(label)
        for root in roots(case):
            carried(root)
            plant(root, "inbox", extra=order)
            plant(root, "processed", confirmed_at=now, extra=order)
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-drain",
                         ("drain", "worker", *_COMMON))
        report.require(
            f"primary/orientation/duplicates-{label}",
            all(_submitted(root) == ["carried work"] and lanes(root) == ["processed"]
                for root in roots(case))
            and all({"teach-1", "old-1"} <= set(cast(list[str],
                                                     document(outcome).get("delivered", [])))
                    for outcome in outcomes),
            f"a pending duplicate of typed work typed again or held the queue: {outcomes!r}")
        identical(case, label)

    # A decisive filing holds just its own pending copy, in the exact
    # words below. Ordinary work passes an ordinary hold, an unsafe
    # archive's included; a pending barrier ranks as its holding
    # filing, so nothing behind it goes and the attempt bound never
    # gets to file the pending copy either.
    held_cases: tuple[tuple[str, str, dict[str, object], bool], ...] = (
        ("failed-ordinary", "failed", {}, True),
        ("unsafe-archive", archive, {}, True),
        ("failed-barrier", "failed", barrier_order, False))
    for label, lane, order, older_goes in held_cases:
        case = fresh(label)
        for root in roots(case):
            carried(root)
            bound: dict[str, object] = ({"delivery_attempts": 3, "tui_delivery_attempts": 3}
                                        if order else {})
            plant(root, "inbox", extra={**order, **bound})
            plant(root, lane, extra=unsafe(**order))
        receipt(case, label, 76, "failed")
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-drain",
                         ("drain", "worker", *_COMMON), 75)
        hold = (f"held by duplicate queue copies: teach-1 also stands filed failed "
                f"(<ROOT>/registry/agents/worker/queue/{lane}/teach-1.json), so this "
                "drain won't type its pending copy; resend under the same id to "
                "recheck arrival, or cancel it with the Rust edition's cancel verb")
        report.require(
            f"primary/orientation/duplicates-{label}",
            all(_submitted(root) == (["carried work"] if older_goes else [])
                and lanes(root) == sorted(["inbox", lane])
                and (older_goes or (root / "registry/agents/worker/queue/inbox/old-1.json")
                     .is_file())
                for root in roots(case))
            and all("teach-1" in cast(list[str], document(outcome).get("pending", []))
                    and hold in str(document(outcome).get("blocked"))
                    and (older_goes
                         or "held by delivery order" in str(document(outcome).get("blocked")))
                    for outcome in outcomes),
            f"a decisive filing didn't hold its pending copy by name: {outcomes!r}")
        identical(case, label)

    # A safe ordinary archive doesn't bar a fresh copy. The copy types
    # without importing the filing's stamps, and delivery
    # consolidation removes the archive.
    case = fresh("safe-archive")
    for root in roots(case):
        plant(root, "inbox")
        plant(root, archive, delivery_error="blocked: nothing was typed",
              reached_target="proven_not", reached_pane="no")
    receipt(case, "safe-archive", 75, "pending")
    outcomes = _pair(harness, report, case, "primary/orientation/duplicates-safe-drain",
                     ("drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/duplicates-safe-archive",
        all(_submitted(root) == ["the teaching"] and lanes(root) == ["processed"]
            and "reached_target" not in stored(root, "processed")
            and "delivery_error" not in stored(root, "processed")
            for root in roots(case)),
        f"a safe archive barred the copy, or its stamps rode into it: {outcomes!r}")
    identical(case, "safe-archive")

    # A live claim holds its pending copy without erroring the drain.
    # The harness holds the per-item claim lock itself, which is what
    # makes the claim live rather than recovery's to quarantine.
    case = fresh("inflight")
    locks: list[int] = []
    try:
        for root in roots(case):
            carried(root)
            plant(root, "inbox")
            plant(root, "inflight", possibly_submitted=True)
            lock = os.open(root / "registry/agents/worker/queue/inflight/teach-1.json.claim",
                           os.O_RDWR | os.O_CREAT, 0o600)
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            locks.append(lock)
        receipt(case, "inflight", 75, "inflight")
        outcomes = _pair(harness, report, case,
                         "primary/orientation/duplicates-inflight-drain",
                         ("drain", "worker", *_COMMON), 75)
        hold = ("held by duplicate queue copies: teach-1 also stands in flight "
                "(<ROOT>/registry/agents/worker/queue/inflight/teach-1.json), so this "
                "drain won't type its pending copy; wait for that claim to settle, "
                "then drain again")
        report.require(
            "primary/orientation/duplicates-inflight",
            all(_submitted(root) == ["carried work"]
                and lanes(root) == ["inbox", "inflight"] for root in roots(case))
            and all(hold in str(document(outcome).get("blocked")) for outcome in outcomes),
            f"a live claim didn't hold its pending copy by name: {outcomes!r}")
    finally:
        for lock in locks:
            os.close(lock)

    # A drain that stops before the held prompt's turn still names
    # it. Python named only a hold its loop visited, so the smaller
    # attempt budget below hid the filing behind the first prompt
    # while Rust's rescan reported it; `_pair` compares the whole
    # blocked reason, clause order included.
    case = fresh("unreached-hold")
    for root in roots(case):
        plant(root, "inbox", "aaa-1", "first work", queued_at=now - 3600,
              delivery_attempts=2, tui_delivery_attempts=2)
        plant(root, "inbox")
        plant(root, "failed", extra=unsafe())
    outcomes = _pair(harness, report, case,
                     "primary/orientation/duplicates-unreached-hold-drain",
                     ("drain", "worker", "--max-attempts", "2", *_COMMON), 75)
    report.require(
        "primary/orientation/duplicates-unreached-hold",
        all(_submitted(root) == [] and lanes(root) == ["failed", "inbox"]
            for root in roots(case))
        and all(str(document(outcome).get("blocked")) == (
            "message aaa-1 reached the maximum delivery-attempt count (2 >= 2); "
            "retained pending; held by duplicate queue copies: teach-1 also stands "
            "filed failed (<ROOT>/registry/agents/worker/queue/failed/teach-1.json), "
            "so this drain won't type its pending copy; resend under the same id to "
            "recheck arrival, or cancel it with the Rust edition's cancel verb")
            for outcome in outcomes),
        f"a drain stopped early didn't name the hold behind it: {outcomes!r}")

    # Expiry reads the one typing-evidence list in both editions. An
    # aged clear copy carrying the flag and a paste write beside a
    # safe archive isn't "never typed", so the pending bound leaves
    # it for the claim rather than cancelling it untyped.
    case = fresh("aged-typed")
    for root in roots(case):
        plant(root, "inbox", queued_at=now - 7 * 3600,
              possibly_submitted=True, paste_written_at=2.0)
        plant(root, archive, queued_at=now - 7 * 3600,
              delivery_error="blocked: nothing was typed",
              reached_target="proven_not", reached_pane="no")
    outcomes = _pair(harness, report, case,
                     "primary/orientation/duplicates-aged-typed-drain",
                     ("drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/duplicates-aged-typed",
        all(_submitted(root) == ["the teaching"] and lanes(root) == ["processed"]
            for root in roots(case))
        and all(document(outcome).get("outcome") == "delivered"
                and not document(outcome).get("cancelled") for outcome in outcomes),
        f"expiry relabelled typed pending work as never typed: {outcomes!r}")

    # Copies that aren't one prompt refuse by name with the same exit
    # and the same words in both editions, and every copy keeps its
    # bytes whole. `send_kind` is identity here on purpose: a teaching
    # and an ordinary prompt that happen to share a text aren't the
    # same prompt, and merging them would let one producer's kind
    # answer for another's work.
    def copies_bytes(case: PairCase) -> list[dict[str, bytes]]:
        return [{path.parent.name: path.read_bytes() for path in sorted(
            (root / "registry/agents/worker/queue").glob("*/teach-1.json"))}
            for root in roots(case)]

    def refused(case: PairCase, label: str, needle: str,
                before: list[dict[str, bytes]]) -> None:
        outcomes = harness.invoke(case, ("drain", "worker", *_COMMON))
        report.require(
            f"primary/orientation/duplicates-{label}",
            outcomes[0].returncode == outcomes[1].returncode != 0
            and outcomes[0].stdout == outcomes[1].stdout
            and outcomes[0].stderr == outcomes[1].stderr
            and needle in outcomes[0].stderr
            and all(_submitted(root) == [] for root in roots(case))
            and copies_bytes(case) == before,
            f"the set didn't refuse identically with nothing moved: {outcomes!r}")

    queue_path = "<ROOT>/registry/agents/worker/queue"
    disagree_cases: tuple[tuple[str, dict[str, object], dict[str, object], str], ...] = (
        ("disagree-text", {}, {"text": "a different prompt"},
         f"message teach-1 has duplicate queue copies that disagree on text "
         f"({queue_path}/inbox/teach-1.json, {queue_path}/failed/teach-1.json); "
         "nothing was moved, so inspect the copies and remove the one that "
         "isn't this prompt"),
        ("disagree-send-kind", {"send_kind": "orientation"}, {"send_kind": "ordinary"},
         "duplicate queue copies that disagree on send_kind"))
    for label, pending_fields, filing_fields, needle in disagree_cases:
        case = fresh(label)
        text = str(filing_fields.pop("text", "the teaching"))
        for root in roots(case):
            plant(root, "inbox", extra=pending_fields)
            plant(root, "failed", text=text, extra={**unsafe(), **filing_fields})
        refused(case, label, needle, copies_bytes(case))

    # A copy whose document names another prompt is the same refusal,
    # caught by the reader before any merge can trust it.
    case = fresh("id-mismatch")
    for root in roots(case):
        plant(root, "inbox")
        plant(root, "failed", extra=unsafe(id="other-1"))
    refused(case, "id-mismatch",
            f'queue artifact {queue_path}/failed/teach-1.json contains a different '
            'message id "other-1" than its file name "teach-1"; nothing was moved, '
            "so inspect the copy and remove or rename the one that isn't this prompt",
            copies_bytes(case))

    # Recovery judges the copies before it rewrites the claim. This
    # used to strip the tracking stamps first, so removing the wrong
    # filing left a quarantine where the claim could have settled;
    # the in-flight bytes now compare identical afterward.
    case = fresh("recovery-disagree")
    for root in roots(case):
        plant(root, "inflight", text="a different prompt", paste_tracking=True,
              inflight_from="inbox", paste_started_at=2.0, extra=barrier_order)
        plant(root, "failed", extra=barrier_order)
    before = copies_bytes(case)
    refused(case, "recovery-disagree", "disagree on text", before)
    report.require(
        "primary/orientation/duplicates-recovery-bytes",
        all(copies.get("inflight") == before[at].get("inflight")
            for at, copies in enumerate(copies_bytes(case))),
        "recovery rewrote the claim before it judged the copies")

    # The latest release is observable where recovery consolidates a
    # claim with every filing: the latest finite stamp wins with its
    # own reason, a tie keeps the first copy in copies order, and the
    # released barrier holds nothing behind it.
    case = fresh("latest-release")
    for root in roots(case):
        carried(root)
        plant(root, "inflight", paste_tracking=True, inflight_from="inbox",
              extra=unsafe(**barrier_order))
        for lane, at, reason in (("failed", 1000.0, "early"),
                                 (archive, 9000.0, "late"),
                                 ("failed-archive-2026-12-17", 9000.0, "tie")):
            plant(root, lane, delivery_order_released_at=at,
                  delivery_order_release_reason=reason, extra=unsafe(**barrier_order))
    outcomes = harness.invoke(case, ("drain", "worker", *_COMMON))
    report.require(
        "primary/orientation/duplicates-latest-release",
        # The quarantine's exit isn't shared yet, as the duplicate
        # case above has it; what both editions owe is the document.
        all(outcome.returncode in (75, 76) for outcome in outcomes)
        and all(_submitted(root) == ["carried work"] and lanes(root) == ["failed"]
                and stored(root, "failed").get("delivery_order_released_at") == 9000.0
                and stored(root, "failed").get("delivery_order_release_reason") == "late"
                for root in roots(case)),
        f"the consolidated filing didn't keep the latest release: {outcomes!r}")

    # A same-id resend reads the same precedence the claim does. A
    # processed record beside a filing answers delivered and takes
    # the filing with it, queue-only and draining alike, rather than
    # whichever phase a reader happened to list first.
    case = fresh("resend-processed")
    for root in roots(case):
        plant(root, "failed", "note-1", "the note", extra=unsafe())
        plant(root, "processed", "note-1", "the note", confirmed_at=now)
        plant(root, "failed", extra=unsafe(**barrier_order))
        plant(root, "processed", confirmed_at=now, extra=barrier_order)
    queued = _pair(harness, report, case,
                   "primary/orientation/duplicates-resend-processed-queue-only", (
                       "send", "worker", "the note", "--message-id", "note-1",
                       "--queue-only", *_COMMON))
    outcomes = _pair(harness, report, case,
                     "primary/orientation/duplicates-resend-processed-send", (
                         "send", "worker", "the teaching", "--message-id", "teach-1",
                         *_COMMON))
    report.require(
        "primary/orientation/duplicates-resend-processed",
        all(_submitted(root) == [] and lanes(root) == ["processed"]
            and lanes(root, "note-1") == ["processed"] for root in roots(case))
        and all(document(outcome).get("outcome") == "delivered"
                for outcome in (*queued, *outcomes)),
        f"a resend didn't settle the filing beside its processed record: "
        f"{queued!r} {outcomes!r}")
    identical(case, "resend-processed")

    # The escape a duplicate hold names, exercised. Proof the pane
    # took the prompt settles the whole set without typing the
    # pending copy — the fixture's transcript already shows it, so a
    # second copy in _submitted is the retype this bars — while a
    # readable, settled composer that doesn't hold it proves
    # non-arrival, which heals the pending copy into the one requeued
    # prompt this send types once.
    for label in ("resend-proof", "resend-heal"):
        case = fresh(label)
        for root in roots(case):
            plant(root, "inbox")
            if label == "resend-proof":
                plant(root, "failed", extra=unsafe())
            else:
                filing = unsafe()
                # A written paste stamp proves arrival, so a heal
                # needs the submission the composer can clear.
                del filing["paste_written_at"]
                plant(root, "failed", extra=filing)
        if label == "resend-proof":
            _change(case, {"submitted": ["the teaching"]})
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-send", (
                             "send", "worker", "the teaching", "--message-id",
                             "teach-1", *_COMMON))
        report.require(
            f"primary/orientation/duplicates-{label}",
            all(_submitted(root) == ["the teaching"] and lanes(root) == ["processed"]
                and (label == "resend-proof"
                     or stored(root, "processed").get("requeues") == 1)
                for root in roots(case))
            and all(document(outcome).get("outcome") == "delivered"
                    for outcome in outcomes),
            f"the same-id recheck didn't settle or heal the set once: {outcomes!r}")
        identical(case, label)

    # A deadline that lands while a drain is already running wins
    # over the attempt bound in both editions. The fixture edits the
    # teaching as the work ahead of it submits, so selection has
    # happened, so no drain-start check can see it; its own
    # tests pin the narrower window, an edit during the teaching's
    # readiness wait, where the reloaded document is judged again.
    # Rust set a spent copy aside expired here while Python filed it
    # possibly submitted, and Python typed a clear one outright.
    # `_pair` compares the whole drain document. The cancelled record
    # itself carries each root's clock twice, in `cancelled_at` and
    # in the reading a passed deadline names, so the case asserts its
    # fields and that reading's shape rather than masking clocks in
    # the shared queue snapshot for every other case.
    deadline_cases: tuple[tuple[str, dict[str, object]], ...] = (
        ("deadline-spent", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                            "not_after": 1000}),
        ("deadline-clear", {"not_after": 1000}),
        ("deadline-invalid", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                              "not_after": "soon"}),
    )
    for label, fields in deadline_cases:
        case = fresh(label)
        for root in roots(case):
            plant(root, "inbox", "aaa-1", "first work", queued_at=now - 3600)
            plant(root, "inbox", queued_at=now - 120)
            plant(root, "inbox", "later-1", "later work", queued_at=now - 30)
        _change(case, {"queue_edit_on_submit": {
            "text": "first work",
            "path": "registry/agents/worker/queue/inbox/teach-1.json",
            "fields": fields}})
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-drain",
                         ("drain", "worker", *_COMMON))
        detail = ('invalid not_after "soon"' if fields["not_after"] == "soon"
                  else r"not_after 1000 passed at \d+")
        report.require(
            f"primary/orientation/duplicates-{label}",
            all(_submitted(root) == ["first work", "later work"]
                and lanes(root) == ["cancelled"]
                and stored(root, "cancelled").get("delivery_state") == "cancelled"
                and stored(root, "cancelled").get("cancel_reason") == "expired"
                and re.fullmatch(detail, str(
                    stored(root, "cancelled").get("cancel_detail"))) is not None
                and stored(root, "cancelled").get("delivery_attempts", 0)
                == fields.get("delivery_attempts", 0)
                and "possibly_submitted" not in stored(root, "cancelled")
                and "transcript_baseline" not in stored(root, "cancelled")
                for root in roots(case))
            and all(document(outcome).get("outcome") == "delivered"
                    and document(outcome).get("cancelled") == ["teach-1"]
                    and document(outcome).get("quarantined") == []
                    and document(outcome).get("delivered") == ["aaa-1", "later-1"]
                    for outcome in outcomes),
            f"a deadline that landed mid-drain didn't win over the bound: {outcomes!r}")

    # Standing at selection, the same documents get the same
    # answer in both editions too, which is the claim the race
    # alone couldn't make: Python used to refuse the queue before
    # selecting anything, so a standing spent and expired prompt
    # got no Python answer at all. A clean copy ends in the expiry
    # pass and a typed one at its turn, in the same words either
    # way, and work behind it goes on.
    standing_cases: tuple[tuple[str, dict[str, object]], ...] = (
        ("deadline-standing", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                               "not_after": 1000}),
        ("deadline-standing-clear", {"not_after": 1000}),
        ("deadline-standing-invalid", {"delivery_attempts": 99,
                                       "tui_delivery_attempts": 99,
                                       "not_after": "soon"}),
        ("deadline-standing-typed", {"delivery_attempts": 99,
                                     "tui_delivery_attempts": 99, "not_after": 1000,
                                     "possibly_submitted": True,
                                     "paste_written_at": 2.0}),
    )
    for label, fields in standing_cases:
        case = fresh(label)
        for root in roots(case):
            plant(root, "inbox", queued_at=now - 120, extra=fields)
            plant(root, "inbox", "later-1", "later work", queued_at=now - 30)
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-drain",
                         ("drain", "worker", *_COMMON))
        detail = ('invalid not_after "soon"' if fields["not_after"] == "soon"
                  else r"not_after 1000 passed at \d+")
        report.require(
            f"primary/orientation/duplicates-{label}",
            all(_submitted(root) == ["later work"]
                and lanes(root) == ["cancelled"]
                and stored(root, "cancelled").get("cancel_reason") == "expired"
                and re.fullmatch(detail, str(
                    stored(root, "cancelled").get("cancel_detail"))) is not None
                and "possibly_submitted" not in stored(root, "cancelled")
                for root in roots(case))
            and all(document(outcome).get("outcome") == "delivered"
                    and document(outcome).get("cancelled") == ["teach-1"]
                    and document(outcome).get("delivered") == ["later-1"]
                    for outcome in outcomes),
            f"a standing deadline didn't get one answer: {outcomes!r}")

    # A tombstone that lands while the work ahead of it types, in
    # the window selection can't see. The copy judgment answers
    # retired, and Python used to set the prompt aside there in
    # hardcoded words, so the operator's reason survived in Rust
    # alone and a count that isn't a count never quarantined. Both
    # editions now let the judgment fall through to the count and
    # the one set-aside reading. The readiness reload is each
    # edition's own tests, as the deadline cases above have it,
    # since this fixture can only write on a submission.
    tombstone = {"path": "registry/agents/worker/queue/cancel/teach-1.json",
                 "document": {"id": "teach-1", "reason": "go without it",
                              "cancelled_at": now}}
    tomb_cases: tuple[tuple[str, dict[str, object]], ...] = (
        ("tombstone-reason", {}),
        ("tombstone-spent", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                             "not_after": 1000}))
    for label, fields in tomb_cases:
        case = fresh(label)
        for root in roots(case):
            plant(root, "inbox", "aaa-1", "first work", queued_at=now - 3600)
            plant(root, "inbox", queued_at=now - 120)
            plant(root, "inbox", "later-1", "later work", queued_at=now - 30)
        _change(case, {"queue_edit_on_submit": {
            "text": "first work",
            **({"path": "registry/agents/worker/queue/inbox/teach-1.json",
                "fields": fields} if fields else {}),
            "writes": [tombstone]}})
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-{label}-drain",
                         ("drain", "worker", *_COMMON))
        report.require(
            f"primary/orientation/duplicates-{label}",
            all(_submitted(root) == ["first work", "later work"]
                and lanes(root) == ["cancelled"]
                and stored(root, "cancelled").get("cancel_reason") == "cancelled"
                and stored(root, "cancelled").get("cancel_detail") == "go without it"
                and stored(root, "cancelled").get("delivery_attempts", 0)
                == fields.get("delivery_attempts", 0)
                and "possibly_submitted" not in stored(root, "cancelled")
                and "transcript_baseline" not in stored(root, "cancelled")
                for root in roots(case))
            and all(document(outcome).get("outcome") == "delivered"
                    and document(outcome).get("cancelled") == ["teach-1"]
                    and document(outcome).get("delivered") == ["aaa-1", "later-1"]
                    for outcome in outcomes),
            f"a tombstone didn't keep its own reason at the turn: {outcomes!r}")
    case = fresh("tombstone-invalid-attempts")
    for root in roots(case):
        plant(root, "inbox", "aaa-1", "first work", queued_at=now - 3600)
        plant(root, "inbox", queued_at=now - 120)
        plant(root, "inbox", "later-1", "later work", queued_at=now - 30)
    _change(case, {"queue_edit_on_submit": {
        "text": "first work",
        "path": "registry/agents/worker/queue/inbox/teach-1.json",
        "fields": {"delivery_attempts": "many"},
        "writes": [tombstone]}})
    outcomes = _pair(harness, report, case,
                     "primary/orientation/duplicates-tombstone-invalid-attempts-drain",
                     ("drain", "worker", *_COMMON), 76)
    report.require(
        "primary/orientation/duplicates-tombstone-invalid-attempts",
        all(_submitted(root) == ["first work", "later work"]
            and lanes(root) == ["cancel", "failed"]
            and stored(root, "failed").get("delivery_attempts") == "many"
            and json.loads((root / "registry/agents/worker/queue/failed"
                            / "teach-1.json.error").read_text(
                                encoding="utf-8")).get("outcome") == "invalid_message"
            for root in roots(case))
        and all(document(outcome).get("quarantined") == ["teach-1"]
                and not document(outcome).get("cancelled")
                for outcome in outcomes),
        f"an invalid count beside a tombstone didn't quarantine: {outcomes!r}")

    # A damaged deadline standing in the queue. Serde refuses a
    # lone surrogate and deep nesting outright, while Python's
    # reader accepted both and the drain raised out of expiry or
    # its atomic write, leaving the prompt standing. Both editions
    # now quarantine the raw bytes and go on; the sidecar's words
    # are each reader's own, so only its outcome is compared.
    for label, damaged in (("surrogate", r'"bad \ud800"'),
                           ("deep", "[" * 10000 + "]" * 10000)):
        case = fresh(f"deadline-damaged-{label}")
        raw = (json.dumps({"id": "teach-1", "text": "the teaching",
                           "queued_at": now - 120, "delivery_attempts": 0})[:-1]
               + ',"not_after":' + damaged + "}")
        for root in roots(case):
            plant(root, "inbox", "later-1", "later work", queued_at=now - 30)
            planted = root / "registry/agents/worker/queue/inbox/teach-1.json"
            planted.write_text(raw, encoding="utf-8")
            os.chmod(planted, 0o600)
        outcomes = _pair(harness, report, case,
                         f"primary/orientation/duplicates-deadline-damaged-{label}-drain",
                         ("drain", "worker", *_COMMON), 76)
        report.require(
            f"primary/orientation/duplicates-deadline-damaged-{label}",
            all(_submitted(root) == ["later work"] and lanes(root) == ["failed"]
                and (root / "registry/agents/worker/queue/failed/teach-1.json"
                     ).read_text(encoding="utf-8") == raw
                and json.loads((root / "registry/agents/worker/queue/failed"
                                / "teach-1.json.error").read_text(
                                    encoding="utf-8")).get("outcome")
                == "invalid_message"
                for root in roots(case))
            and all(document(outcome).get("quarantined") == ["teach-1"]
                    and not document(outcome).get("cancelled")
                    and document(outcome).get("delivered") == ["later-1"]
                    for outcome in outcomes),
            f"a damaged deadline didn't quarantine raw: {outcomes!r}")

    # A future hand edit in `inbox/` is the one split left, since
    # writers put a real deadline in `inbox.v2/`: Python refuses it
    # whole at selection and Rust types it in order. The same
    # edition runs in both projects at each step, as `_queue_lanes`
    # has it.
    case = fresh("deadline-future")
    for root in roots(case):
        plant(root, "inbox", queued_at=now - 120,
              not_after=int((now + 3600) * 1000))
        plant(root, "inbox", "later-1", "later work", queued_at=now - 30)
    future_refused = tuple(harness._invoke_one(harness.python, root, ("drain", "worker", *_COMMON))
                    for root in roots(case))
    report.require(
        "primary/orientation/duplicates-deadline-future-python",
        all(outcome.returncode == 75
            and "which carries not_after" in outcome.stderr
            and "only the Rust edition of agentctl honours" in outcome.stderr
            for outcome in future_refused)
        and all(_submitted(root) == [] and lanes(root) == ["inbox"]
                for root in roots(case)),
        f"Python selected a future inbox deadline: {future_refused!r}")
    drained = tuple(harness._invoke_one(harness.rust, root, ("drain", "worker", *_COMMON))
                    for root in roots(case))
    report.require(
        "primary/orientation/duplicates-deadline-future-rust",
        all(outcome.returncode == 0
            and not document(outcome).get("cancelled")
            and document(outcome).get("delivered") == ["teach-1", "later-1"]
            for outcome in drained)
        and all(_submitted(root) == ["the teaching", "later work"]
                and lanes(root) == ["processed"] for root in roots(case)),
        f"Rust didn't type a future inbox deadline in order: {drained!r}")


def _adv_orientation(harness: Harness, report: Report) -> None:
    """#3351 agentctl-cli-slice2: the `adv` groups, their prefixes, and the old spellings.

    The listings aren't compared byte for byte across editions, because the editions don't
    register the same verbs and a listing that pretended otherwise would be the overstatement
    this slice removes. What's shared is the shape — the first lines, the five groups, the
    verbs both editions have — beside what each edition alone lists or leaves out. Moved verbs
    get the stronger check: one per group, reached by its old spelling and by `adv`, with the
    editions agreeing with each other and each edition agreeing with itself exactly. The
    harness captures both streams, so that exactness is also the alias promise: an old
    spelling in a pipe says nothing extra anywhere. Chat carries help, listings and refusals
    only, because the editions run different transports and the guard refuses a chat verb
    outright; Rust-only chat administration is covered by Rust tests, not by this file.
    """
    case = harness.case("primary-adv")
    listings = [harness.invoke(case, arguments)
                for arguments in (("adv",), ("adv", "--help"), ("adv", "-h"))]
    for seat, edition in enumerate(("python", "rust")):
        outcome = listings[0][seat]
        lines = outcome.stdout.splitlines()
        report.require(
            f"primary/adv/listing/{edition}",
            all(listing[seat] == outcome for listing in listings)
            and outcome.returncode == 0 and not outcome.stderr
            and lines[:3] == ["Advanced commands", "",
                               "Usage: agentctl adv <GROUP> <COMMAND> [OPTIONS]"]
            and all(any(line.strip().startswith(group) for line in lines)
                    for group in ("delivery", "session", "ops", "recovery", "chat"))
            and all(word in outcome.stdout.lower()
                    for word in ("prefix", "alias", "script")),
            f"the adv listing isn't the shared one: {outcome!r}")
    # Each group with the verbs both editions register, then the names only Rust lists. The
    # Python listing must leave those out, refusals included: `pacing`, `tabs`, `services`
    # and `team` answer under `adv` without being offered there.
    groups = (
        ("delivery", "Delivery evidence", {"receipt", "prompts", "answer"},
         {"failed", "queue", "pacing", "requests"}),
        ("session", "Naming internals",
         {"anchor", "promote", "bind-session", "bind-profile"}, {"rebind-slot"}),
        ("ops", "Operations",
         {"watch", "watch-agents", "install-units", "redact", "kill-pid", "migrate",
          "migrate-layout"},
         {"tabs", "services", "health", "shutdown"}),
        ("recovery", "Recovery", {"restore", "restore-teams", "reset", "repair"},
         {"team", "recovery", "takeover"}),
        ("chat", "Chat administration", {"launch", "init", "tick", "run", "deregister"},
         {"health", "jam", "grant", "alarm"}),
    )
    for group, title, shared, rust_only in groups:
        forms = [harness.invoke(case, arguments) for arguments in
                 (("adv", group), ("adv", group, "--help"), ("adv", group[0]))]
        for seat, name in enumerate(("python", "rust")):
            outcome = forms[0][seat]
            entries = _listing_entries(outcome.stdout)
            report.require(
                f"primary/adv/group/{group}/{name}",
                all(form[seat] == outcome for form in forms)
                and outcome.returncode == 0 and not outcome.stderr
                and outcome.stdout.splitlines()[:3] == [
                    f"agentctl adv {group}: {title}", "",
                    f"Usage: agentctl adv {group} <COMMAND> [OPTIONS]"]
                and shared <= entries
                and (entries.isdisjoint(rust_only) if name == "python"
                     else rust_only <= entries),
                f"the {group} listing doesn't match what {name} registers: {outcome!r}")

    # One moved verb per group, both ways. The dry run goes first, on a registry that doesn't
    # exist yet, so its report is the empty one both editions print; the others name an agent
    # that isn't there, which every edition refuses before it touches Herdr.
    moved: dict[str, tuple[Outcome, Outcome]] = {}
    for group, verb, expected in (
            ("ops", ("migrate-layout",), 0),
            ("delivery", ("prompts", "ghost"), 75),
            ("session", ("anchor", "ghost"), 75),
            ("recovery", ("reset", "ghost"), 75)):
        alias = _pair(harness, report, case, f"primary/adv/moved/{group}/alias",
                      (*verb, *_COMMON), expected)
        under = _pair(harness, report, case, f"primary/adv/moved/{group}/adv",
                      ("adv", group, *verb, *_COMMON), expected)
        moved[group] = under
        report.require(
            f"primary/adv/moved/{group}/same-command",
            alias == under
            and all("agentctl: note:" not in outcome.stderr for outcome in alias)
            and (all(not outcome.stderr
                     and isinstance(_json(outcome), dict) for outcome in alias)
                 if expected == 0 else True),
            f"the old spelling and adv aren't the same command in a pipe: {alias!r} {under!r}")
        if group == "ops":
            # A prefix at each level reaches the same verb, while the registry is still the
            # absent one the dry run just reported on.
            report.require(
                "primary/adv/prefix-verb",
                harness.invoke(case, ("adv", "o", "migrate-l", *_COMMON)) == under,
                "a group and verb prefix didn't reach migrate-layout")
    # Globals stand before `adv` as well as after the full verb, and an exact name beats the
    # longer name it prefixes: `watch` is its own help, not an ambiguous prefix of
    # `watch-agents`, and the globals are still in that help.
    report.require(
        "primary/adv/globals-before",
        harness.invoke(case, (*_COMMON, "adv", "delivery", "prompts", "ghost"))
        == moved["delivery"],
        "globals before adv changed the command")
    exact = harness.invoke(case, ("adv", "ops", "watch", "--help"))
    report.require(
        "primary/adv/exact-wins",
        exact == harness.invoke(case, ("watch", "--help"))
        and all(outcome.returncode == 0 and not outcome.stderr
                and "--registry" in outcome.stdout for outcome in exact),
        f"an exact watch wasn't its own help, globals included: {exact!r}")

    # The prefix and position errors are one contract, so they're paired as exact bytes. A
    # top-level prefix stays each parser's own usage error, because prefixes live inside `adv`
    # and nowhere else.
    for label, arguments, error in (
            ("ambiguous", ("adv", "recovery", "res"),
             "agentctl: ambiguous adv prefix 'res' in 'adv recovery': "
             "restore, restore-teams, reset\n"),
            ("unknown-group", ("adv", "bogus"),
             "agentctl: unknown adv group 'bogus' "
             "(groups: delivery, session, ops, recovery, chat)\n"),
            ("unknown-verb", ("adv", "recovery", "bogus"),
             "agentctl: unknown adv command 'bogus' in 'adv recovery' "
             "(run 'agentctl adv recovery' to list its commands)\n"),
            ("middle-global", ("adv", "--registry", "<ROOT>/registry", "ops", "watch"),
             "agentctl: unexpected '--registry' inside 'adv'; global options go before "
             "'adv' or after the full command\n"),
            ("middle-global-group", ("adv", "ops", "--registry", "<ROOT>/registry", "watch"),
             "agentctl: unexpected '--registry' inside 'adv ops'; global options go before "
             "'adv' or after the full command\n")):
        outcomes = harness.invoke(case, (*_COMMON, *arguments))
        report.require(
            f"primary/adv/{label}",
            all(outcome.returncode == 2 and not outcome.stdout
                and outcome.stderr == error for outcome in outcomes),
            f"the editions don't refuse {arguments} in the same sentence: {outcomes!r}")
    outcomes = harness.invoke(case, ("wat", *_COMMON))
    report.require(
        "primary/adv/top-level-prefix",
        all(outcome.returncode == 2 and not outcome.stdout for outcome in outcomes),
        f"a top-level prefix ran something: {outcomes!r}")

    # The four names Python refuses without registering them. This follows the watch and
    # restore groups, where `_rust_only` pins a Python refusal by name beside the Rust
    # behaviour, except that the Python outcome itself is what's compared here, so the pair
    # is read directly. `--bogus` keeps the Rust side a usage error — no tab pass, service
    # refresh or team driver starts — while still proving the routing: clap names the bogus
    # option rather than an unknown `adv` command, and it says exactly what it says at the
    # top level, because the prescan hands it the same argv.
    for group, name in (("delivery", "pacing"), ("ops", "tabs"), ("ops", "services"),
                        ("recovery", "team")):
        top = harness.invoke(case, (name, "--bogus", *_COMMON))
        under = harness.invoke(case, ("adv", group, name, "--bogus", *_COMMON))
        report.require(
            f"primary/adv/refused-by-name/{name}",
            under == top
            and top[0].returncode == 2 and not top[0].stdout
            and _RUST_ONLY_REFUSAL in top[0].stderr
            and top[1].returncode == 2 and "--bogus" in top[1].stderr
            and "unknown adv" not in top[1].stderr
            and "traceback" not in top[0].stderr.lower()
            and "panicked" not in top[1].stderr.lower(),
            f"{name} doesn't refuse under adv as it does at the top: {top!r} {under!r}")

    # Chat, as far as a differential can honestly take it. The help page a verb prints is the
    # same either way round, and `chat --help` points at where administration went.
    report.require(
        "primary/adv/chat-verb-help",
        harness.invoke(case, ("adv", "chat", "run", "--help"))
        == harness.invoke(case, ("chat", "run", "--help")),
        "adv chat run --help isn't the chat run help page")
    for edition, outcome in zip(("python", "rust"),
                                harness.invoke(case, ("chat", "--help")), strict=True):
        report.require(
            f"primary/adv/chat-help/{edition}",
            outcome.returncode == 0 and not outcome.stderr
            and "agentctl adv chat" in " ".join(outcome.stdout.split()),
            f"chat help doesn't say where administration went: {outcome!r}")
    # The hole this slice could have opened, proved closed. Python's chat ignores --herdr-bin,
    # so a guard that only looked at the first word would have let `adv chat run` reach the
    # Herdr installed on the host. The guard is asked directly rather than through an invoke,
    # because an invoke that refused would log a host CLI call and fail the harness for doing
    # its job; the hermetic tests drive a recording edition through the same shapes to prove
    # nothing starts.
    for root in (case.python_root, case.rust_root):
        fixture = str(root / "fake-herdr")
        refused = [host_cli_refusal(root, arguments) for arguments in (
            ["adv", "chat", "run"],
            ["adv", "chat", "run", "--herdr-bin", fixture],
            ["--herdr-bin", fixture, "adv", "c", "r"],
            ["-C", "proj", "--from-session", "fixture", "adv", "cha", "ru",
             "--herdr-bin", fixture],
        )]
        report.require(
            f"primary/adv/guard-chat/{root.parent.name}",
            all(refusal is not None and refusal[0] == "herdr"
                and "ignores --herdr-bin" in refusal[1] for refusal in refused),
            f"the guard let a chat shape through: {refused!r}")


def _grant_manager(root: Path, name: str, lead: str = "lead") -> None:
    """A current explicit manager grant, as the Rust writer stamps
    it and as the Python tests spell one. The recorded root is
    provenance, so the grant stays current through a stage that
    designates nobody, and a nested row keeps the role in its
    extensions, where its control fields live. Fixtures that mean a
    real manager need one, since an assigned edge alone creates no
    authority in either edition any more."""
    def record(agent: str) -> dict[str, object]:
        return cast("dict[str, object]", json.loads(
            (root / "registry/agents" / agent / "agent.json").read_text(encoding="utf-8")))

    path = root / "registry/agents" / name / "agent.json"
    document = record(name)
    root_token = record(lead)["token"]
    role: dict[str, object] = {
        "schema": "agentctl-manager-role/v1", "state": "granted",
        "grant_id": hashlib.sha256(name.encode()).hexdigest()[:32],
        "root": {"name": lead,
                 "registry": os.path.realpath(root / "registry"),
                 "token": root_token},
        "changed_at": 1.0,
        "proof": {"kind": "designated-coordinator", "agent": lead,
                  "token": root_token},
        "charter_attempt": 1,
    }
    if str(document.get("schema", "")).startswith("agentctl-session/"):
        extensions = document.setdefault("extensions", {})
        cast("dict[str, object]", extensions)["manager_role"] = role
    else:
        document["manager_role"] = role
    path.write_text(json.dumps(document), encoding="utf-8")
    os.chmod(path, 0o600)


def _ordering(harness: Harness, report: Report) -> None:
    """#2950 agentctl-tab-ordering-policy: both editions list agents in
    the owner order — lead, liaison seat, subcoord by transitive
    count, thread-pinned worker, then workers by name — and an ended
    binding does not pin. The parents are the role-effective ones, so
    the fixture grants `sub` and `nested-parent` real manager roles:
    an assigned edge alone creates no authority, and ungranted they
    would hold nothing while every leaf rolled up to the lead, which
    would stop this case pinning the field sources it exists for.
    Granting them doesn't restore the old counts, because the root
    fallback hangs every parentless readable agent under the lead,
    so the lead's `children_count` grows with each free-floating
    leaf and its transitive count is every other readable agent,
    which is why it lists ahead of the bridge seat. Loose-permission
    bridge state marks nobody in either edition, an invalid
    designation leaves no root at all — the granted subtrees stand
    and the former lead, whom nobody granted, ranks as a worker — a
    corrupt-token record counts for nobody, and a nested row's
    extensions edge counts as a report in both. Round 3 pins the
    record-kind field source (a flat record's extensions edge and a
    nested row's top-level edge count for nobody, a malformed
    top-level edge shadows no extensions edge, a nested parent's
    extensions former tokens resolve), edge-registry spellings
    (a `..` spelling and a NUL byte resolve to no parent), and the
    designation corners (a reserved name, an empty token, and a
    non-finite `set_at` designate nobody). The
    fixture Herdr models one pane, so the fleet beyond the started
    lead is cloned from its record (distinct tokens, panes and tabs)
    and the shared order is pinned through the record-only listing,
    which reads no pane."""
    case = harness.case(
        "primary-ordering",
        state={"empty_environment": ["AGENTCTL_CHAT_BRIDGE_INDEX"]})
    outcomes = _pair(harness, report, case, "ordering/start-lead", (
        "start", "lead", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "claude", "--model", "chosen-model",
        "--resume", "session-lead",
        "--harness-arg=--dangerously-skip-permissions", *_COMMON))
    if not all(outcome.returncode == 0 for outcome in outcomes):
        return

    def record(root: Path, name: str) -> dict[str, object]:
        return cast("dict[str, object]", json.loads(
            (root / "registry/agents" / name / "agent.json").read_text(encoding="utf-8")))

    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        registry_text = os.path.realpath(registry)
        template = record(root, "lead")
        for index, name in enumerate(
                ["liaison", "sub", "leaf", "pinned-one", "ended-one", "aardvark"]):
            document = dict(template)
            document.update({
                "name": name,
                "token": f"{name}-generation",
                "pane_id": f"w1:p{100 + index}",
                "tab_id": f"w1:t{100 + index}",
                "terminal_id": None,
                "native_session": None,
                "session_agent": None,
                "session_value": None,
            })
            for field in ("created_by", "managed_by", "manager_role",
                          "parked", "unowned", "finished"):
                document.pop(field, None)
            directory = registry / "agents" / name
            directory.mkdir(mode=0o700)
            (directory / "agent.json").write_text(
                json.dumps(document), encoding="utf-8")
            os.chmod(directory / "agent.json", 0o600)

        def set_manager(child: str, parent: str) -> None:
            path = registry / "agents" / child / "agent.json"
            document = record(root, child)
            document["managed_by"] = {
                "agent": parent, "registry": registry_text,
                "token": record(root, parent)["token"], "proof": "assigned",
            }
            path.write_text(json.dumps(document), encoding="utf-8")
            os.chmod(path, 0o600)

        set_manager("sub", "lead")
        set_manager("leaf", "sub")
        # `sub` means a real sub-coordinator here, and the assigned
        # edge to it proves nothing on its own. Without this grant
        # `leaf` rolls up to the lead, `sub` ranks as a worker, and
        # every count below pins the fallback alone.
        _grant_manager(root, "sub")
        (registry / "coordinator.json").write_text(json.dumps({
            "schema": "agentctl-coordinator/v1", "name": "lead",
            "token": record(root, "lead")["token"], "set_at": 0,
        }), encoding="utf-8")
        os.chmod(registry / "coordinator.json", 0o600)
        state = registry / "bridges" / "slack"
        (state / "requests").mkdir(parents=True)
        (state / "replies").mkdir()
        for directory in (state, state / "requests", state / "replies"):
            os.chmod(directory, 0o700)
        (state / "bridge.json").write_text(json.dumps({
            "version": 1,
            "config": {
                "subscription_plugin": "fixture",
                "channel_ids": ["spaces/example"],
                "allowed_senders": ["users/owner"],
                "agent_name": "liaison",
                "agent_label": "liaison",
                "outbound_enabled": False,
                "ack_reaction": None,
            },
        }), encoding="utf-8")

        def binding(thread: str, name: str, state_name: str) -> dict[str, object]:
            return {
                "channel_id": "c1", "thread_id": thread, "agent_name": name,
                "agent_token": record(root, name)["token"],
                "root_message_id": f"m-{thread}", "opened_at_millis": 1,
                "state": state_name,
                "parent_notice_id": f"chat-bind-{thread}", "parent_notified": True,
            }

        os.chmod(state / "bridge.json", 0o600)
        (state / "thread-bindings.json").write_text(json.dumps({
            "schema": "agentctl-chat-bindings/v1",
            "bindings": [
                binding("t1", "pinned-one", "active"),
                binding("t2", "ended-one", "ended"),
            ],
        }), encoding="utf-8")

    # The lead lists ahead of the bridge seat, and that isn't the seat
    # rule working: lead members order by transitive count first, the
    # fallback gives the lead every other readable agent (6 here), and
    # no liaison seat can match a count that already contains it.
    want = ["lead", "liaison", "sub", "pinned-one", "aardvark", "ended-one", "leaf"]
    # The record-only rows themselves differ in fields outside this
    # case's subject (the Rust record row carries `capabilities`, the
    # Python one does not), so the shared surface pinned here is the
    # order and the children counts, edition by edition. The lead's
    # count is `sub` plus the four parentless lanes the fallback hung
    # under it, not the one edge that names it; `children_count` is a
    # nesting count, so it isn't the lead's cap span either. Every
    # stage below restates the whole map, because a stage that drops
    # the designation moves the lead's count too.
    counts_want = {"lead": 5, "sub": 1}

    def check_order(label: str, expected: list[str], *, returncode: int = 0) -> None:
        python, rust = harness.invoke(case, ("list", "--no-probe", *_COMMON))
        for edition, outcome in (("python", python), ("rust", rust)):
            rows = _json(outcome)
            listed = [row.get("name") for row in rows] if isinstance(rows, list) else []
            counts = {
                row.get("name"): row.get("children_count")
                for row in rows if isinstance(rows, list) and isinstance(row, dict)
            } if isinstance(rows, list) else {}
            report.require(
                f"ordering/{label}/{edition}-order",
                outcome.returncode == returncode and listed == expected
                and all(counts.get(name, 0) == counts_want.get(name, 0) for name in expected),
                f"expected owner order {expected} with counts {counts_want} "
                f"and exit {returncode}, got {listed} with counts {counts}: {outcome!r}")

    check_order("list-no-probe", want)
    # A bridge state with loose permissions is rejected by the Rust
    # inspection, so neither edition marks its target lead or pins
    # its bindings: the liaison and the pinned worker rank as plain
    # workers by name.
    for root in (case.python_root, case.rust_root):
        os.chmod(root / "registry/bridges/slack", 0o750)
    check_order(
        "loose-bridge",
        ["lead", "sub", "aardvark", "ended-one", "leaf", "liaison", "pinned-one"])
    for root in (case.python_root, case.rust_root):
        os.chmod(root / "registry/bridges/slack", 0o700)
    check_order("bridge-restored", want)
    # A designation with an invalid schema designates nobody in
    # either edition, and losing the root loses the fallback with it.
    # The liaison alone holds the lead class, `sub` keeps `leaf`
    # because its grant doesn't go stale when the root does, and the
    # former lead holds nothing at all: nobody granted it, so `sub`'s
    # assigned edge to it authorizes nothing and `sub` walks off the
    # end of the chain into no parent. The lead ranks among the
    # workers by name rather than as a coordinator by a count it no
    # longer has.
    for root in (case.python_root, case.rust_root):
        designation = root / "registry/coordinator.json"
        designation.write_text(json.dumps({
            "schema": "agentctl-coordinator/v2", "name": "lead",
            "token": record(root, "lead")["token"], "set_at": 0,
        }), encoding="utf-8")
        os.chmod(designation, 0o600)
    counts_want = {"sub": 1}
    check_order(
        "invalid-designation",
        ["liaison", "sub", "pinned-one", "aardvark", "ended-one", "lead", "leaf"])
    for root in (case.python_root, case.rust_root):
        designation = root / "registry/coordinator.json"
        designation.write_text(json.dumps({
            "schema": "agentctl-coordinator/v1", "name": "lead",
            "token": record(root, "lead")["token"], "set_at": 0,
        }), encoding="utf-8")
        os.chmod(designation, 0o600)
    counts_want = {"lead": 5, "sub": 1}
    check_order("designation-restored", want)
    # A corrupt-token leaf reporting to `sub` counts for nobody in
    # either edition (the readable-records filter excludes it), and
    # a nested row whose `managed_by` edge lives in its extensions
    # counts as a report of `sub` in both. The two land in separate
    # stages so each count is pinned on its own.
    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        registry_text = os.path.realpath(registry)
        template = record(root, "lead")
        sub_document = record(root, "sub")
        edge = {
            "agent": "sub", "registry": registry_text,
            "token": sub_document["token"], "proof": "assigned",
        }
        corrupt = dict(template)
        corrupt.update({
            "name": "corrupt-leaf", "token": "Bad Token!",
            "pane_id": "w1:p200", "tab_id": "w1:t200",
            "terminal_id": None, "native_session": None,
            "session_agent": None, "session_value": None,
            "managed_by": edge,
        })
        corrupt.pop("created_by", None)
        corrupt.pop("unowned", None)
        corrupt_directory = registry / "agents" / "corrupt-leaf"
        corrupt_directory.mkdir(mode=0o700)
        (corrupt_directory / "agent.json").write_text(
            json.dumps(corrupt), encoding="utf-8")
        os.chmod(corrupt_directory / "agent.json", 0o600)
    # The corrupt leaf alone first: `sub` keeps its one true report
    # and the lead gains nothing, since the readable-records filter
    # drops the corrupt row before the tree is derived, so a build
    # that counts it fails here rather than hiding behind the
    # extensions leaf's count below. The row still lists, as a
    # worker by name.
    counts_want = {"lead": 5, "sub": 1}
    check_order(
        "corrupt-alone",
        ["lead", "liaison", "sub", "pinned-one", "aardvark",
         "corrupt-leaf", "ended-one", "leaf"],
        returncode=1)
    # Then the nested row whose edge lives in its extensions: only
    # now does `sub` gain its second child.
    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        registry_text = os.path.realpath(registry)
        template = record(root, "lead")
        sub_document = record(root, "sub")
        edge = {
            "agent": "sub", "registry": registry_text,
            "token": sub_document["token"], "proof": "assigned",
        }
        ext_document = {
            "schema": "agentctl-session/v2",
            "name": "ext-leaf",
            "token": "ext-leaf-generation",
            "created_at": template["created_at"],
            "lifecycle": template["lifecycle"],
            "launch": {
                "schema": "agentctl-launch/v1",
                "harness": template["harness"],
                "cwd": template["cwd"],
                "adapter": "herdr",
                "mode": "interactive",
                "backend": "herdr",
                "model": template.get("model"),
                "resume": template.get("resume"),
                "profile": template.get("profile"),
                "argv": [template["harness"], *cast(list[object], template["arguments"])],
                "environment_names": template.get("environment_names", []),
                "runtime_home": None,
                "runtime_ownership": "owned",
                "executable": None,
            },
            "workspace_id": template.get("workspace_id"),
            "tab_id": "w1:t201",
            "pane_id": "w1:p201",
            "startup_warning": None,
            "effective_reasoning_effort": template.get("effective_reasoning_effort"),
            "resolved_model": None,
            "model_override": None,
            "args_override": None,
            "user_args": None,
            "masked_paths": [],
            "masked_paths_override": None,
            "error": None,
            "paused": False,
            "pane_reported_by_agentctl": False,
            "foreign_shell_identity": None,
            "runner_identity": None,
            "extensions": {"managed_by": edge},
            "session_agent": None,
            "session_value": None,
            "goal": None,
            "goal_delivery": None,
            "goal_session_id": None,
            "goal_command": None,
            "goal_messages": {},
            "goal_message_id": None,
            "custom_process_identity": None,
        }
        ext_directory = registry / "agents" / "ext-leaf"
        ext_directory.mkdir(mode=0o700)
        (ext_directory / "agent.json").write_text(
            json.dumps(ext_document), encoding="utf-8")
        os.chmod(ext_directory / "agent.json", 0o600)
    counts_want = {"lead": 5, "sub": 2}
    # The corrupt row makes the listing exit 1 in both editions,
    # with the same order and counts on stdout.
    check_order(
        "corrupt-record",
        ["lead", "liaison", "sub", "pinned-one", "aardvark",
         "corrupt-leaf", "ended-one", "ext-leaf", "leaf"],
        returncode=1)

    # Round 3 field-source parity: each edition reads a control
    # field only where the record kind keeps it.
    def write_agent(root: Path, name: str, document: dict[str, object]) -> None:
        directory = root / "registry/agents" / name
        directory.mkdir(mode=0o700)
        (directory / "agent.json").write_text(
            json.dumps(document), encoding="utf-8")
        os.chmod(directory / "agent.json", 0o600)

    def sub_edge(root: Path, **overrides: object) -> dict[str, object]:
        edge: dict[str, object] = {
            "agent": "sub", "registry": os.path.realpath(root / "registry"),
            "token": record(root, "sub")["token"], "proof": "assigned",
        }
        edge.update(overrides)
        return edge

    def flat_document(
            root: Path, name: str, extra: dict[str, object]) -> dict[str, object]:
        document = dict(record(root, "lead"))
        document.update({
            "name": name, "token": f"{name}-generation",
            "pane_id": f"w1:p-{name}", "tab_id": f"w1:t-{name}",
            "terminal_id": None, "native_session": None,
            "session_agent": None, "session_value": None,
        })
        document.pop("created_by", None)
        document.pop("managed_by", None)
        document.pop("unowned", None)
        document.update(extra)
        return document

    def nested_document(
            root: Path, name: str, extensions: dict[str, object],
            top: dict[str, object] | None = None) -> dict[str, object]:
        template = record(root, "lead")
        document: dict[str, object] = {
            "schema": "agentctl-session/v2",
            "name": name,
            "token": f"{name}-generation",
            "created_at": template["created_at"],
            "lifecycle": template["lifecycle"],
            "launch": {
                "schema": "agentctl-launch/v1",
                "harness": template["harness"],
                "cwd": template["cwd"],
                "adapter": "herdr",
                "mode": "interactive",
                "backend": "herdr",
                "model": template.get("model"),
                "resume": template.get("resume"),
                "profile": template.get("profile"),
                "argv": [template["harness"],
                         *cast(list[object], template["arguments"])],
                "environment_names": template.get("environment_names", []),
                "runtime_home": None,
                "runtime_ownership": "owned",
                "executable": None,
            },
            "workspace_id": template.get("workspace_id"),
            "tab_id": f"w1:t-{name}",
            "pane_id": f"w1:p-{name}",
            "startup_warning": None,
            "effective_reasoning_effort": template.get("effective_reasoning_effort"),
            "resolved_model": None,
            "model_override": None,
            "args_override": None,
            "user_args": None,
            "masked_paths": [],
            "masked_paths_override": None,
            "error": None,
            "paused": False,
            "pane_reported_by_agentctl": False,
            "foreign_shell_identity": None,
            "runner_identity": None,
            "extensions": extensions,
            "session_agent": None,
            "session_value": None,
            "goal": None,
            "goal_delivery": None,
            "goal_session_id": None,
            "goal_command": None,
            "goal_messages": {},
            "goal_message_id": None,
            "custom_process_identity": None,
        }
        document.update(top or {})
        return document

    def add_agent(name: str, make: Callable[[Path], dict[str, object]]) -> None:
        for root in (case.python_root, case.rust_root):
            write_agent(root, name, make(root))

    # A flat leaf whose edge sits only in `extensions` has no edge
    # either edition reads, so `sub` keeps two children and the
    # fallback puts the leaf under the lead instead. That second
    # half is the sharper pin now: a build that read the extensions
    # edge would move both counts, not one.
    add_agent("flat-ext-leaf", lambda root: flat_document(
        root, "flat-ext-leaf", {"extensions": {"managed_by": sub_edge(root)}}))
    counts_want = {"lead": 6, "sub": 2}
    workers = ["aardvark", "corrupt-leaf", "ended-one", "ext-leaf",
               "flat-ext-leaf", "leaf"]
    check_order(
        "flat-extensions-edge",
        ["lead", "liaison", "sub", "pinned-one", *workers], returncode=1)
    # A nested leaf whose edge sits only at the top level likewise.
    add_agent("nested-top-leaf", lambda root: nested_document(
        root, "nested-top-leaf", {}, top={"managed_by": sub_edge(root)}))
    counts_want = {"lead": 7, "sub": 2}
    workers = [*workers, "nested-top-leaf"]
    check_order(
        "nested-top-edge",
        ["lead", "liaison", "sub", "pinned-one", *workers], returncode=1)
    # A nested leaf whose malformed top-level `managed_by` shadows
    # nothing: its extensions edge counts, and `sub` has three.
    add_agent("nested-shadow-leaf", lambda root: nested_document(
        root, "nested-shadow-leaf", {"managed_by": sub_edge(root)},
        top={"managed_by": "not-an-edge"}))
    counts_want = {"lead": 7, "sub": 3}
    workers = ["aardvark", "corrupt-leaf", "ended-one", "ext-leaf",
               "flat-ext-leaf", "leaf", "nested-shadow-leaf", "nested-top-leaf"]
    check_order(
        "nested-shadowed-edge",
        ["lead", "liaison", "sub", "pinned-one", *workers], returncode=1)
    # A child naming a nested parent's extensions former token
    # counts as that parent's report in both editions. The parent
    # needs a grant for the same reason `sub` does: ungranted, the
    # former token would still resolve and the walk would still pass
    # through it to the lead, so the stage would pin token
    # resolution nowhere a reader could see. The grant rides in the
    # extensions beside the former tokens, which pins that field
    # source a second time. The parent itself has no edge, so the
    # fallback adds it to the lead.
    add_agent("nested-parent", lambda root: nested_document(
        root, "nested-parent",
        {"former_tokens": ["nested-parent-old-generation"]}))
    for root in (case.python_root, case.rust_root):
        _grant_manager(root, "nested-parent")
    add_agent("former-child", lambda root: flat_document(
        root, "former-child", {"managed_by": {
            "agent": "nested-parent",
            "registry": os.path.realpath(root / "registry"),
            "token": "nested-parent-old-generation", "proof": "assigned",
        }}))
    counts_want = {"lead": 8, "sub": 3, "nested-parent": 1}
    workers = ["aardvark", "corrupt-leaf", "ended-one", "ext-leaf",
               "flat-ext-leaf", "former-child", "leaf",
               "nested-shadow-leaf", "nested-top-leaf"]
    check_order(
        "nested-former-tokens",
        ["lead", "liaison", "sub", "nested-parent", "pinned-one", *workers],
        returncode=1)
    # Edge-registry spellings: a `..` spelling and a NUL byte name
    # no parent in either edition (and crash neither listing), so
    # both leaves land on the lead through the fallback while `sub`
    # keeps three. The lead ends with ten direct children and a
    # transitive count of fourteen: every readable agent but itself,
    # the corrupt row excluded.
    add_agent("dotdot-leaf", lambda root: flat_document(
        root, "dotdot-leaf", {"managed_by": sub_edge(
            root,
            registry=f"{os.path.realpath(root / 'registry')}/agents/..")}))
    add_agent("nul-leaf", lambda root: flat_document(
        root, "nul-leaf",
        {"managed_by": sub_edge(root, registry="x\u0000y")}))
    workers = ["aardvark", "corrupt-leaf", "dotdot-leaf", "ended-one",
               "ext-leaf", "flat-ext-leaf", "former-child", "leaf",
               "nested-shadow-leaf", "nested-top-leaf", "nul-leaf"]
    final_order = ["lead", "liaison", "sub", "nested-parent",
                   "pinned-one", *workers]
    counts_want = {"lead": 10, "sub": 3, "nested-parent": 1}
    check_order("edge-registry-spellings", final_order, returncode=1)
    # Designation corners designate nobody in both editions: a
    # reserved name carrying the lead's token, an empty token with
    # an empty former token on the lead's record, and a non-finite
    # `set_at`. The liaison alone holds the lead class, the two
    # granted subtrees stand exactly as they stood under the root,
    # and everything the fallback was holding — the former lead
    # included — has no parent and ranks by name. So the worker list
    # gains `lead` in alphabetical place rather than keeping the
    # lead at the head of the coordinators, and its count goes to
    # zero while `sub` and `nested-parent` lose nothing.
    nobody_workers = ["aardvark", "corrupt-leaf", "dotdot-leaf", "ended-one",
                      "ext-leaf", "flat-ext-leaf", "former-child", "lead",
                      "leaf", "nested-shadow-leaf", "nested-top-leaf",
                      "nul-leaf"]
    nobody_order = ["liaison", "sub", "nested-parent",
                    "pinned-one", *nobody_workers]
    counts_want = {"sub": 3, "nested-parent": 1}

    def write_designation_text(text: Callable[[Path], str]) -> None:
        for root in (case.python_root, case.rust_root):
            designation = root / "registry/coordinator.json"
            designation.write_text(text(root), encoding="utf-8")
            os.chmod(designation, 0o600)

    write_designation_text(lambda root: json.dumps({
        "schema": "agentctl-coordinator/v1", "name": "agents",
        "token": record(root, "lead")["token"], "set_at": 0,
    }))
    check_order("reserved-designation", nobody_order, returncode=1)
    # `departures` holds one marker per token, so it reserves the
    # same way in both editions.
    write_designation_text(lambda root: json.dumps({
        "schema": "agentctl-coordinator/v1", "name": "departures",
        "token": record(root, "lead")["token"], "set_at": 0,
    }))
    check_order("departures-designation", nobody_order, returncode=1)
    for root in (case.python_root, case.rust_root):
        document = record(root, "lead")
        document["former_tokens"] = [""]
        path = root / "registry/agents/lead/agent.json"
        path.write_text(json.dumps(document), encoding="utf-8")
        os.chmod(path, 0o600)
    write_designation_text(lambda root: json.dumps({
        "schema": "agentctl-coordinator/v1", "name": "lead",
        "token": "", "set_at": 0,
    }))
    check_order("empty-token-designation", nobody_order, returncode=1)
    write_designation_text(lambda root: (
        '{"schema": "agentctl-coordinator/v1", "name": "lead", '
        f'"token": {json.dumps(record(root, "lead")["token"])}, '
        '"set_at": 1e999}'))
    check_order("nonfinite-set-at-designation", nobody_order, returncode=1)
    write_designation_text(lambda root: (
        '{"schema": "agentctl-coordinator/v1", "name": "lead", '
        f'"token": {json.dumps(record(root, "lead")["token"])}, '
        f'"set_at": 1{"0" * 400}}}'))
    check_order("overflow-set-at-designation", nobody_order, returncode=1)
    write_designation_text(lambda root: json.dumps({
        "schema": "agentctl-coordinator/v1", "name": "lead",
        "token": record(root, "lead")["token"], "set_at": 0,
    }))
    counts_want = {"lead": 10, "sub": 3, "nested-parent": 1}
    check_order("designation-restored-final", final_order, returncode=1)
    # The status row has to agree whole, `children_count` 10 and the
    # empty former token included.
    _pair(harness, report, case, "ordering/status-lead", ("status", "lead", *_COMMON))


def _tab_hygiene_states(harness: Harness, report: Report, case: PairCase, kind: str) -> None:
    """Pin the tab_hygiene states both editions judge alike (#2878).

    A fake systemctl (the AGENTCTL_SYSTEMCTL seam both editions read)
    answers from a mode file this function rewrites between phases;
    its keeper ExecStart names $PWD/registry, which is the querying
    edition's own case root. Timer state lives in each registry, the
    health file in one shared XDG state directory.
    """
    label = f"primary/{kind}"
    boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    scratch = Path(tempfile.mkdtemp(prefix="agentctl-tab-hygiene-differential-"))
    mode_file = scratch / "mode"
    script = scratch / "systemctl"
    script.write_text(
        "#!/bin/sh\n"
        f'mode=$(cat "{mode_file}")\n'
        'if [ "$2" = "is-active" ]; then\n'
        '  case "$3" in\n'
        '    agent-watch.service) '
        'if [ "$mode" = keeper ] || [ "$mode" = both ] || [ "$mode" = keeper-timer-boot ]; '
        "then echo active; else echo inactive; fi;;\n"
        '    *.timer) '
        'if [ "$mode" = timer ] || [ "$mode" = timer-never ] || [ "$mode" = both ]; '
        "then echo active; else echo inactive; fi;;\n"
        "    *) echo inactive;;\n"
        "  esac\n"
        "  exit 0\n"
        "fi\n"
        'if [ "$2" = "is-enabled" ]; then\n'
        '  case "$3" in\n'
        '    agent-watch.service) '
        'if [ "$mode" = keeper ] || [ "$mode" = both ] || [ "$mode" = keeper-timer-boot ]; '
        "then echo enabled; else echo disabled; fi;;\n"
        '    *.timer) '
        'if [ "$mode" = timer ] || [ "$mode" = both ] || [ "$mode" = keeper-timer-boot ]; '
        "then echo enabled; else echo disabled; fi;;\n"
        "    *) echo disabled;;\n"
        "  esac\n"
        "  exit 0\n"
        "fi\n"
        'if [ "$2" = "show" ] && [ "$3" = "agent-watch.service" ]; then\n'
        '  echo "ExecStart={ path=/bin/agentctl ; argv[]=/bin/agentctl '
        '--registry $PWD/registry watch ; }"\n'
        "  exit 0\n"
        "fi\n"
        'echo "Result=success"\n'
        'echo "ExecMainStatus=0"\n'
        'if [ "$mode" = timer-never ]; then echo "ExecMainStartTimestamp="; '
        'else echo "ExecMainStartTimestamp=2026-12-08 00:00:00 UTC"; fi\n'
    )
    script.chmod(0o700)
    prior_systemctl = os.environ.get("AGENTCTL_SYSTEMCTL")
    prior_state = os.environ.get("XDG_STATE_HOME")
    os.environ["AGENTCTL_SYSTEMCTL"] = str(script)
    registries = [root / "registry" for root in (case.python_root, case.rust_root)]

    def timer_state(boot_id: str, checked_at: float) -> None:
        for registry in registries:
            (registry / "tab-hygiene.json").write_text(json.dumps({
                "schema": "agentctl-tab-hygiene/v1",
                "checked_at": checked_at,
                "boot_id": boot_id,
                "closed_bare_shells": [],
            }))

    def status_of(outcome: Outcome) -> dict[str, object]:
        status = _json(outcome)
        hygiene = status.get("tab_hygiene") if isinstance(status, dict) else None
        return hygiene if isinstance(hygiene, dict) else {}

    prior_restore: dict[Path, bytes | None] = {}

    def restore_prior_restore() -> None:
        for registry, contents in prior_restore.items():
            if contents is None:
                (registry / "restore.json").unlink(missing_ok=True)
            else:
                (registry / "restore.json").write_bytes(contents)

    try:
        # No systemctl at all (#3402): no probe is attempted, and an
        # ordinary command says nothing about gardening -- no object
        # in status or list, no warning -- in either edition. This
        # phase is the one place the missing program is the subject,
        # since every other case gets the harness's fake manager. A
        # pin and a foreground watch are facts about this registry,
        # so each keeps its object on the same host, and a systemctl
        # that's there and failing keeps its object too: the recording
        # shim is what proves the probes really happen when the tool
        # exists, four to an edition.
        os.environ["AGENTCTL_SYSTEMCTL"] = "/nonexistent/agentctl-differential-systemctl"
        for command in (("status", "worker"), ("list",)):
            outcomes = _pair(harness, report, case,
                             f"{label}/tab-hygiene-no-systemctl-{command[0]}",
                             (*command, *_COMMON))
            documents = [_json(outcome) for outcome in outcomes]
            rows = [row for document in documents
                    for row in ([document] if isinstance(document, dict)
                                else document if isinstance(document, list) else [])]
            report.require(
                f"{label}/tab-hygiene-no-systemctl-{command[0]}-silent",
                bool(rows)
                and all(isinstance(row, dict) and "tab_hygiene" not in row for row in rows)
                and all("tab hygiene" not in outcome.stderr for outcome in outcomes),
                f"missing systemctl didn't stay silent alike: {outcomes!r}")
        for registry in registries:
            (registry / "tab-hygiene.pin").write_text("manual layout\n")
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-no-systemctl-pin",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-no-systemctl-pinned",
                       hygiene.get("state") == "pinned-off"
                       and hygiene.get("pin_reason") == "manual layout",
                       f"a pin went silent without systemctl: {hygiene!r}")
        for registry in registries:
            (registry / "tab-hygiene.pin").unlink()
        own_start = Path(f"/proc/{os.getpid()}/stat").read_text().rpartition(")")[2].split()[19]
        checked_at = time.time()
        for registry in registries:
            (registry / "tab-hygiene-foreground.json").write_text(json.dumps({
                "schema": "agentctl-tab-hygiene-foreground/v1",
                "pid": os.getpid(), "pid_start": own_start, "boot_id": boot,
                "checked_at": checked_at, "interval_seconds": 60.0,
            }))
        python, _ = _pair(harness, report, case,
                          f"{label}/tab-hygiene-no-systemctl-foreground",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-no-systemctl-foreground-on",
                       hygiene.get("state") == "on" and hygiene.get("via") == "foreground",
                       f"a foreground watch went silent without systemctl: {hygiene!r}")
        for registry in registries:
            (registry / "tab-hygiene-foreground.json").unlink()
        probe_log = scratch / "systemctl.log"
        failing = scratch / "failing-systemctl"
        failing.write_text(
            "#!/bin/sh\n"
            f'printf "%s\\n" "$*" >> {probe_log}\n'
            "echo 'Failed to connect to bus: No such file or directory' >&2\n"
            "exit 1\n")
        failing.chmod(0o700)
        os.environ["AGENTCTL_SYSTEMCTL"] = str(failing)
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-failing-systemctl",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        probes = probe_log.read_text().splitlines() if probe_log.exists() else []
        report.require(f"{label}/tab-hygiene-failing-systemctl-unknown",
                       hygiene.get("state") == "unknown" and hygiene.get("via") == "none"
                       and hygiene.get("detail") == (
                           "the keeper unit cannot be probed: "
                           "Failed to connect to bus: No such file or directory")
                       and len(probes) == 8
                       and all("is-active" in probe or "is-enabled" in probe
                               for probe in probes),
                       f"a failing systemctl wasn't probed alike: {hygiene!r} {probes!r}")
        os.environ["AGENTCTL_SYSTEMCTL"] = str(script)
        # Off: no runner active.
        mode_file.write_text("off")
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-off-status",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-off",
                       hygiene.get("state") == "off" and hygiene.get("via") == "none"
                       and hygiene.get("fix") == "agentctl tabs enable",
                       f"off state not reported: {hygiene!r}")
        # Foreground runner (#3208): no systemd runner active, a
        # record naming this live process, fresh and same-boot, is on
        # via foreground in both editions; a dead pid is off with the
        # foreground fix. The records are removed before later phases.
        own_start = Path(f"/proc/{os.getpid()}/stat").read_text().rpartition(")")[2].split()[19]
        for phase, pid in (("on", os.getpid()), ("off", 2**22 + 12345)):
            checked_at = time.time()
            for registry in registries:
                (registry / "tab-hygiene-foreground.json").write_text(json.dumps({
                    "schema": "agentctl-tab-hygiene-foreground/v1",
                    "pid": pid, "pid_start": own_start, "boot_id": boot,
                    "checked_at": checked_at, "interval_seconds": 60.0,
                }))
            python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-foreground-{phase}",
                              ("status", "worker", *_COMMON))
            hygiene = status_of(python)
            report.require(f"{label}/tab-hygiene-foreground-{phase}-state",
                           hygiene.get("state") == phase and hygiene.get("via") == "foreground"
                           and (phase == "on" or "Hosts without systemd" in str(hygiene.get("fix"))),
                           f"foreground {phase} state not reported: {hygiene!r}")
        for registry in registries:
            (registry / "tab-hygiene-foreground.json").unlink()
        # Timer on: same-boot fresh pass.
        mode_file.write_text("timer")
        timer_state(boot, time.time())
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-timer-status",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-timer-on",
                       hygiene.get("state") == "on" and hygiene.get("via") == "timer",
                       f"timer-on state not reported: {hygiene!r}")
        # Other-boot timer pass: never ran this boot.
        mode_file.write_text("timer-never")
        timer_state("other-boot", time.time())
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-timer-other-boot",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-timer-other-boot-off",
                       hygiene.get("state") == "off"
                       and "another boot" in str(hygiene.get("detail")),
                       f"other-boot timer not off: {hygiene!r}")
        # Both runners active.
        mode_file.write_text("both")
        timer_state(boot, time.time())
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-both-status",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-both-on",
                       hygiene.get("state") == "on" and hygiene.get("via") == "watch"
                       and "both the keeper and the timer are active" in str(hygiene.get("detail"))
                       and "exactly one runner" in str(hygiene.get("detail"))
                       and "disable one runner" in str(hygiene.get("fix")),
                       f"both-runners state not reported: {hygiene!r}")
        # Boot-both, keeper side (#2878 M3): a healthy keeper beside
        # a boot-enabled timer reads on with the boot problem in the
        # detail and the clearing enable as the fix, in both
        # editions — never identical to clean.
        mode_file.write_text("keeper-timer-boot")
        state_home = scratch / "state"
        health = state_home / "agentctl" / "watch" / "health.json"
        health.parent.mkdir(parents=True, exist_ok=True)
        os.environ["XDG_STATE_HOME"] = str(state_home)
        health.write_text(json.dumps({
            "checked_at": time.time(),
            "boot_id": boot,
            "duties": {"tab_hygiene": True},
            "closed_bare_shells": [],
        }))
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-boot-both-watch",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-boot-both-watch-on",
                       hygiene.get("state") == "on" and hygiene.get("via") == "watch"
                       and "enabled for boot" in str(hygiene.get("detail"))
                       and hygiene.get("fix") == "agentctl tabs enable",
                       f"keeper boot-both not reported: {hygiene!r}")
        # Boot-both, timer side: the timer gardens beside a keeper
        # listed in restore.json units; the fix names the timer
        # enable that clears that listing.
        mode_file.write_text("timer")
        timer_state(boot, time.time())
        for registry in registries:
            restore_path = registry / "restore.json"
            prior_restore[registry] = (
                restore_path.read_bytes() if restore_path.exists() else None
            )
            restore_path.write_text(json.dumps({
                "schema": "agentctl-restore/v1",
                "units": ["agent-watch.service"],
            }))
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-boot-both-timer",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-boot-both-timer-on",
                       hygiene.get("state") == "on" and hygiene.get("via") == "timer"
                       and "enabled for boot" in str(hygiene.get("detail"))
                       and hygiene.get("fix") == "agentctl tabs enable --timer",
                       f"timer boot-both not reported: {hygiene!r}")
        restore_prior_restore()
        # Stale keeper health: the detail carries a seconds-ago count
        # computed at run time, so pin the judged state per edition
        # rather than byte equality of that count.
        mode_file.write_text("keeper")
        state_home = scratch / "state"
        health = state_home / "agentctl" / "watch" / "health.json"
        health.parent.mkdir(parents=True, exist_ok=True)
        os.environ["XDG_STATE_HOME"] = str(state_home)
        health.write_text(json.dumps({
            "checked_at": time.time() - 10_000,
            "boot_id": boot,
            "duties": {"tab_hygiene": True},
            "closed_bare_shells": [],
        }))
        outcomes = harness.invoke(case, ("status", "worker", *_COMMON))
        report.require(f"{label}/tab-hygiene-stale-health",
                       all(outcome.returncode == 0
                           and status_of(outcome).get("state") == "off"
                           and status_of(outcome).get("via") == "watch"
                           and "stale" in str(status_of(outcome).get("detail"))
                           for outcome in outcomes),
                       f"stale health not off in both editions: {outcomes!r}")
        # A boolean checked_at names no pass time in either edition.
        health.write_text(json.dumps({
            "checked_at": True,
            "boot_id": boot,
            "duties": {"tab_hygiene": True},
            "closed_bare_shells": [],
        }))
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-boolean-checked-at",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-boolean-checked-at-off",
                       hygiene.get("state") == "off"
                       and hygiene.get("detail") == "the watch health file names no pass time",
                       f"boolean checked_at not rejected: {hygiene!r}")
        # A config the Rust loader rejects reads unknown in both.
        for registry in registries:
            (registry / "watch.json").write_text(json.dumps({
                "schema": "agentctl-watch/v1",
                "duties": {"bogus": True},
            }))
        python, _ = _pair(harness, report, case, f"{label}/tab-hygiene-invalid-config",
                          ("status", "worker", *_COMMON))
        hygiene = status_of(python)
        report.require(f"{label}/tab-hygiene-invalid-config-unknown",
                       hygiene.get("state") == "unknown"
                       and hygiene.get("duty_tab_hygiene") is None,
                       f"invalid config not unknown: {hygiene!r}")
    finally:
        restore_prior_restore()
        for registry in registries:
            (registry / "watch.json").unlink(missing_ok=True)
            (registry / "tab-hygiene.json").unlink(missing_ok=True)
        if prior_systemctl is None:
            os.environ.pop("AGENTCTL_SYSTEMCTL", None)
        else:
            os.environ["AGENTCTL_SYSTEMCTL"] = prior_systemctl
        if prior_state is None:
            os.environ.pop("XDG_STATE_HOME", None)
        else:
            os.environ["XDG_STATE_HOME"] = prior_state
        shutil.rmtree(scratch, ignore_errors=True)


def _lifecycle(harness: Harness, report: Report) -> None:
    for kind in ("codex", "claude"):
        case = harness.case(f"primary-{kind}")
        if not _start(harness, report, case, f"primary/{kind}/start", "--harness", kind,
                      "--model", "chosen-model", "--resume", "session-1", "--harness-arg=--extra",
                      "--env", "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
                      "--env", "LITERAL= spaces $(unexpanded) = remain "):
            continue
        for command in (("status", "worker"), ("list",), ("wait", "worker", "--timeout", "0")):
            _pair(harness, report, case, f"primary/{kind}/{command[0]}", (*command, *_COMMON))
        expected_args = (["resume", "session-1", "--no-alt-screen"] if kind == "codex"
                         else ["--resume", "session-1"]) + ["--model", "chosen-model"] + (
                             ["--config", "model_reasoning_effort=medium"] if kind == "codex"
                             else ["--effort", "medium"]) + (
                             ["--yolo"] if kind == "codex" else ["--dangerously-skip-permissions"]) + ["--extra"]
        report.require(f"primary/{kind}/native-launch-presets",
                       all(_state(root).get("launch_arguments") == expected_args
                           for root in (case.python_root, case.rust_root)), "native launch argv was changed or split")
        expected_environment = [
            "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
            "LITERAL= spaces $(unexpanded) = remain ",
        ]
        report.require(f"primary/{kind}/literal-tab-environment",
                       all(_state(root).get("tab_environment") == expected_environment
                           for root in (case.python_root, case.rust_root)),
                       "tab environment was changed, split, or reordered")
        python, _ = _pair(harness, report, case, f"primary/{kind}/metadata", ("status", "worker", *_COMMON))
        status = _json(python)
        report.require(f"primary/{kind}/metadata-contract", isinstance(status, dict)
                       and all(status.get(key) == value for key, value in {
                           "name": "worker", "adapter": "herdr", "mode": "interactive", "backend": "herdr",
                           "paused": False, "runtime_home": None,
                           "capabilities": _OWNED_CAPABILITIES,
                           "pane_id": "w1:p1", "session_value": "session-1", "lifecycle": "running",
                       }.items()), f"missing canonical identity: {status!r}")
        report.require(f"primary/{kind}/environment-not-in-status",
                       isinstance(status, dict)
                       and all(entry not in json.dumps(status) for entry in expected_environment),
                       f"status exposed launch environment values: {status!r}")
        hygiene = status.get("tab_hygiene") if isinstance(status, dict) else None
        # The case's own fake manager knows no units and its watch
        # state is empty (#3165), so an ordinary status is off via
        # none on every host; anything else means an ambient
        # service manager or health file leaked into the pair.
        report.require(f"primary/{kind}/tab-hygiene-object",
                       hygiene == {
                           "state": "off", "via": "none", "unit": None,
                           "duty_tab_hygiene": True, "pin_reason": None,
                           "last_pass": None, "fix": "agentctl tabs enable",
                           "detail": "no keeper or timer is active",
                       },
                       f"status tab_hygiene is not the fixture's answer: {hygiene!r}")
        # A pin written identically to both registries reads back
        # pinned-off in status and list (#2878); the tabs subcommands
        # themselves are Rust-only, so no pair is run for them.
        for root in (case.python_root, case.rust_root):
            (root / "registry" / "tab-hygiene.pin").write_text("manual layout\n")
        python, _ = _pair(harness, report, case, f"primary/{kind}/tab-hygiene-pinned-status", ("status", "worker", *_COMMON))
        pinned = _json(python)
        report.require(f"primary/{kind}/tab-hygiene-pinned",
                       isinstance(pinned, dict)
                       and pinned.get("tab_hygiene", {}).get("state") == "pinned-off"
                       and pinned.get("tab_hygiene", {}).get("pin_reason") == "manual layout",
                       f"pinned tab_hygiene not reported: {pinned!r}")
        _pair(harness, report, case, f"primary/{kind}/tab-hygiene-pinned-list", ("list", *_COMMON))
        for root in (case.python_root, case.rust_root):
            (root / "registry" / "tab-hygiene.pin").unlink()
        _tab_hygiene_states(harness, report, case, kind)
        _pair(harness, report, case, f"primary/{kind}/bind", ("bind-session", "worker", "session-1", *_GOAL_COMMAND, *_COMMON))
        _pair(harness, report, case, f"primary/{kind}/goal-absent", ("goal", "worker", *_COMMON))
        python, _ = _pair(harness, report, case, f"primary/{kind}/set-goal", ("goal", "worker", "finish review", *_COMMON))
        goal = _json(python)
        report.require(f"primary/{kind}/goal-evidence", isinstance(goal, dict)
                       and goal.get("goal") == "finish review" and goal.get("delivery") == "delivered"
                       and goal.get("source") == ("native" if kind == "codex" else "requested")
                       and goal.get("native_status") == ("active" if kind == "codex" else "unverified"),
                       f"requested and native goal state were conflated: {goal!r}")
        _pair(harness, report, case, f"primary/{kind}/read-goal", ("goal", "worker", *_COMMON))
        text = "literal 'quotes' and $(unexpanded)\nsecond line"
        _pair(harness, report, case, f"primary/{kind}/send", ("send", "worker", text, "--message-id", "followup", *_COMMON))
        # A resend naming a delivered id answers its definite state and
        # types nothing new (#2874); the exactly-once check below pins it.
        _pair(harness, report, case, f"primary/{kind}/duplicate-id", ("send", "worker", text, "--message-id", "followup", *_COMMON))
        report.require(f"primary/{kind}/send-exactly-once", all(_submission_count(root, text) == 1
                       for root in (case.python_root, case.rust_root)), "explicit ID was delivered twice")
        typed = [_state(root).get("submitted") for root in (case.python_root, case.rust_root)]
        lasts = [value[-1] if isinstance(value, list) and value and isinstance(value[-1], str) else ""
                 for value in typed]
        report.require(f"primary/{kind}/sender-header",
                       all(SENDER_HEADER.match(last) and last.endswith("\n" + text) for last in lasts)
                       and lasts[0].split("\n", 1)[0] == lasts[1].split("\n", 1)[0],
                       f"send did not open the prompt with the same sender header: {lasts!r}")
        for root in (case.python_root, case.rust_root):
            (root / "prompt.txt").write_text("file instruction\nwith newline\n", encoding="utf-8")
        _pair(harness, report, case, f"primary/{kind}/send-file", ("send", "worker", "--file", "<ROOT>/prompt.txt", *_COMMON))
        _pair(harness, report, case, f"primary/{kind}/read", ("read", "worker", "--lines", "17", *_COMMON))
        report.require(f"primary/{kind}/read-snapshot", all((root / "registry/agents/worker/output.json").is_file()
                       for root in (case.python_root, case.rust_root)), "read did not retain its documented terminal snapshot")
        _pair(harness, report, case, f"primary/{kind}/stop", ("stop", "worker", *_COMMON))
        _pair(harness, report, case, f"primary/{kind}/list-stopped", ("list", *_COMMON))
        report.require(f"primary/{kind}/exact-pane-retirement", all(
            _state(root).get("closed_panes") == [_fixture_identity(root)[0]] and not (root / "registry/agents/worker").exists()
            and len(list((root / "registry/archive").iterdir())) == 1
                       for root in (case.python_root, case.rust_root)), "owned pane or archival contract diverged")

    custom = harness.case("primary-existing-native-kind")
    # A Herdr-native kind has no structured effort adapter, so it cannot
    # declare the effort the launch rule requires: both editions refuse
    # the start (rc 2, no record) rather than launch it undeclared.
    _pair(harness, report, custom, "primary/native-kind/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "third-party", *_COMMON,
    ), 2)
    report.require("primary/native-kind/no-record",
                   all(not (root / "registry/agents/worker").exists()
                       for root in (custom.python_root, custom.rust_root)),
                   "refused native-kind start recorded an agent")


def _conversations(harness: Harness, report: Report) -> None:
    case = harness.case("primary-claude-conversation")
    _change(case, {"sessionless": True})
    outcomes = _pair(harness, report, case, "primary/conversation/claude/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", "--harness", "claude", *_COMMON,
    ))
    for edition, root, outcome in zip(("python", "rust"), (case.python_root, case.rust_root), outcomes, strict=True):
        if outcome.returncode:
            continue
        value = json.loads(outcome.stdout)
        native = value.get("native_session")
        arguments = _state(root).get("launch_arguments")
        report.require(f"primary/conversation/claude/provenance/{edition}",
                       isinstance(native, dict) and set(native) == {"schema", "agent", "value", "source"}
                       and native.get("schema") == "agentctl-native-session/v1"
                       and native.get("agent") == "claude" and native.get("source") == "asserted"
                       and isinstance(native.get("value"), str)
                       and re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}", native["value"]) is not None
                       and arguments == ["--session-id", native["value"], "--effort", "medium",
                                           "--dangerously-skip-permissions"]
                       and value.get("session_value") is None,
                       f"generated conversation not retained separately from routing identity: {value!r}")
    _pair(harness, report, case, "primary/conversation/claude/status", ("status", "worker", *_COMMON))
    _pair(harness, report, case, "primary/conversation/claude/list", ("list", *_COMMON))
    _pair(harness, report, case, "primary/conversation/claude/stop", ("stop", "worker", *_COMMON))
    for selector in ("--session-id=foreign", "--continue", "-rforeign", "-cforeign", "--fork-session"):
        rejected = harness.case(f"primary-claude-conversation-conflict-{selector}")
        _pair(harness, report, rejected, f"primary/conversation/claude/refuse-{selector}", (
            "start", "worker", "--cwd", "<ROOT>", "--harness", "claude", f"--harness-arg={selector}", *_COMMON,
        ), 75)
        report.require(f"primary/conversation/claude/no-allocation-{selector}",
                       all(not (root / "registry/agents/worker").exists() for root in (rejected.python_root, rejected.rust_root)),
                       "conflicting conversation allocated a runtime")
    forked = harness.case("primary-claude-resume-fork")
    _pair(harness, report, forked, "primary/conversation/claude/refuse-resume-fork", (
        "start", "worker", "--cwd", "<ROOT>", "--harness", "claude", "--resume", "chosen-conversation",
        "--harness-arg=--fork-session", *_COMMON,
    ), 75)
    report.require("primary/conversation/claude/no-allocation-resume-fork",
                   all(not (root / "registry/agents/worker").exists() for root in (forked.python_root, forked.rust_root)),
                   "fork selector allocated a replacement conversation")
    mismatch = harness.case("primary-resume-conversation-mismatch")
    _change(mismatch, {"session_value_override": "wrong-conversation"})
    _pair(harness, report, mismatch, "primary/conversation/resume/mismatch", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", "--harness", "codex",
        "--resume", "chosen-conversation", "--brief", "must never arrive", *_COMMON,
    ), 75)
    report.require("primary/conversation/resume/no-brief",
                   all(not _submitted(root) for root in (mismatch.python_root, mismatch.rust_root)),
                   "brief reached a contradictory conversation")


def _launch_specs(harness: Harness, report: Report) -> None:
    """Both editions write, validate, and refuse the same launch spec and promote states."""
    case = harness.case("primary-launch-spec")
    outcomes = _pair(harness, report, case, "primary/launch-spec/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", "--harness", "claude", *_COMMON,
    ))
    for edition, outcome in zip(("python", "rust"), outcomes, strict=True):
        status = json.loads(outcome.stdout) if outcome.returncode == 0 else {}
        spec = status.get("launch_spec")
        report.require(f"primary/launch-spec/start/{edition}",
                       isinstance(spec, dict) and spec.get("schema") == "agentctl-launch-spec/v1"
                       and spec.get("source") == "start" and spec.get("argv") == status.get("arguments")
                       and spec.get("executable") is None
                       and isinstance(spec.get("native_session"), dict)
                       and spec["native_session"].get("source") == "asserted",
                       f"start did not record its exact launch: {status!r}")
    secret_case = harness.case("primary-launch-spec-secret")
    secret = "[REDACTED]"
    secret_outcomes = _pair(harness, report, secret_case, "primary/launch-spec/secret/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", "--harness", "claude",
        "--harness-arg=--api-key", f"--harness-arg={secret}", f"--harness-arg=--meta-tag={secret}", *_COMMON,
    ))
    _pair(harness, report, secret_case, "primary/launch-spec/secret/status", ("status", "worker", *_COMMON))
    _pair(harness, report, secret_case, "primary/launch-spec/secret/list", ("list", *_COMMON))
    for edition, outcome in zip(("python", "rust"), secret_outcomes, strict=True):
        shown = json.loads(outcome.stdout) if outcome.returncode == 0 else {}
        spec = shown.get("launch_spec") if isinstance(shown, dict) else None
        report.require(f"primary/launch-spec/secret/{edition}",
                       outcome.returncode == 0 and secret not in outcome.stdout
                       and isinstance(spec, dict)
                       and spec.get("argv") == ["--session-id", "<set>", "--effort", "<set>",
                                                "--dangerously-skip-permissions", "--api-key", "<set>",
                                                "--meta-tag=<set>"],
                       f"a secret-looking launch value reached status output: {outcome.stdout!r}")
        state = _state(secret_case.python_root if edition == "python" else secret_case.rust_root)
        report.require(f"primary/launch-spec/secret/record/{edition}",
                       secret in json.dumps(state.get("launch_arguments")),
                       "the recorded launch lost its exact vector")
    _pair(harness, report, case, "primary/launch-spec/promote-running", ("promote", "worker", *_COMMON), 75)
    for root in (case.python_root, case.rust_root):
        path = root / "registry/agents/worker/agent.json"
        document = json.loads(path.read_text(encoding="utf-8"))
        document["launch_spec"]["source"] = "guess"
        path.write_text(json.dumps(document), encoding="utf-8")
    _pair(harness, report, case, "primary/launch-spec/malformed-status", ("status", "worker", *_COMMON), 75)
    configured = harness.case("primary-launch-spec-wrkslots")
    for value, expected in (("relative/wrkslots", 75), ("/opt/wrkslots", 0)):
        for root in (configured.python_root, configured.rust_root):
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700, exist_ok=True)
            init_case_repository(root)
            (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            config = directory / "profiles.json"
            config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "wrkslots": value, "profiles": {}}),
                              encoding="utf-8")
            config.chmod(0o600)
        _pair(harness, report, configured, f"primary/launch-spec/wrkslots-config/{value}",
              ("profiles", "--cwd", "<ROOT>"), expected)
    launch_env = harness.case("primary-launch-env-config")
    launch_env_cases: tuple[tuple[str, dict[str, object], int], ...] = (
        ("relative-env-file", {"env_file": "relative/env.sh"}, 75),
        ("unknown-key", {"path": ["/opt/bin"]}, 75),
        ("duplicate-directory", {"path_prepend": ["/opt/bin", "/opt/bin"]}, 75),
        ("valid", {"env_file": "/opt/team/env.sh", "path_prepend": ["/opt/team/bin"]}, 0),
    )
    for label, launch_value, expected in launch_env_cases:
        for root in (launch_env.python_root, launch_env.rust_root):
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700, exist_ok=True)
            init_case_repository(root)
            (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            config = directory / "profiles.json"
            config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "launch_env": launch_value,
                                          "profiles": {}}),
                              encoding="utf-8")
            config.chmod(0o600)
        _pair(harness, report, launch_env, f"primary/launch-env-config/{label}",
              ("profiles", "--cwd", "<ROOT>"), expected)
    # A top-level key from a newer agentctl is warned about and ignored, identically in both editions.
    newer = harness.case("primary-unknown-top-level-config")
    for root in (newer.python_root, newer.rust_root):
        directory = root / ".agentctl"
        directory.mkdir(mode=0o700, exist_ok=True)
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        config = directory / "profiles.json"
        config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "zz_future": {"on": True},
                                      "a_future": 1, "profiles": {}}),
                          encoding="utf-8")
        config.chmod(0o600)
    _pair(harness, report, newer, "primary/unknown-top-level-config",
          ("profiles", "--cwd", "<ROOT>"), 0)
    # So is a key inside a profile or its agentcloud settings, named by its path (#809
    # chat-bridge-json-forward-compat).
    for root in (newer.python_root, newer.rust_root):
        config = root / ".agentctl" / "profiles.json"
        config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "env": {},
                       "surprise": True},
        }}), encoding="utf-8")
    _pair(harness, report, newer, "primary/unknown-profile-key",
          ("profiles", "--cwd", "<ROOT>"), 0)
    # ... but a duplicate key is refused there as everywhere else in the file.
    for root in (newer.python_root, newer.rust_root):
        config = root / ".agentctl" / "profiles.json"
        config.write_text('{"schema": "agentctl-profiles/v1", "profiles": {}, "x": {"a": 1, "a": 2}}',
                          encoding="utf-8")
    _pair(harness, report, newer, "primary/unknown-top-level-config/duplicate",
          ("profiles", "--cwd", "<ROOT>"), 75)


def _set_record_status(harness: Harness, report: Report, case: PairCase) -> None:
    """A record `agentctl set` changed (#2558): override, structured effort and
    last-change log written into both editions' copies; both compose the same
    next-launch vector and redact the log the same way."""
    token = "sk-cross-token-2558"
    base = ["--dangerously-enable-internet-mode", "--dangerously-bypass-approvals-and-sandbox"]
    originals: dict[Path, bytes] = {}
    for root in (case.python_root, case.rust_root):
        path = root / "registry/agents/worker/agent.json"
        originals[path] = path.read_bytes()
        record = _record_document(path)
        record["args_override"] = base
        record["reasoning_effort"] = "low"
        record["args_change"] = {
            "change": "set", "by": "cli", "at": 0.0,
            "previous": [*base, f"--api-key={token}"], "arguments": base,
            "previous_reasoning_effort": "ultra", "reasoning_effort": "low",
            "effort_before_override": "ultra",
        }
        path.write_text(json.dumps(record), encoding="utf-8")
    expected = ["--no-alt-screen", "--model", "gpt-6-astra", "--config",
                "model_reasoning_effort=low", *base]
    rows: dict[str, list[object]] = {}
    for view in ("--show-argv", None):
        arguments = ("status", "worker", *((view,) if view else ()), *_COMMON)
        python, rust = harness.invoke(case, arguments)
        label = f"set-record/status{'-show-argv' if view else ''}"
        values: list[object] = []
        for outcome in (python, rust):
            try:
                row: object = json.loads(outcome.stdout)
            except ValueError:
                row = None
            values.append(row)
        rows[label] = values
        python_row, rust_row = values
        report.require(
            label + "/agree",
            python.returncode == rust.returncode == 0
            and isinstance(python_row, dict) and isinstance(rust_row, dict)
            and python_row.get("effective_args") == rust_row.get("effective_args")
            and python_row.get("args_override") == rust_row.get("args_override")
            and python_row.get("args_change") == rust_row.get("args_change"),
            f"editions disagree on a set record: python={python!r} rust={rust!r}",
        )
    shown = rows["set-record/status-show-argv"][1]
    report.require(
        "set-record/effective-args",
        isinstance(shown, dict) and shown.get("effective_args") == expected,
        f"composed next launch is not the relaunch vector: {shown!r}",
    )
    redacted = rows["set-record/status"]
    report.require(
        "set-record/redacted",
        all(token not in json.dumps(row) for row in redacted),
        f"a human-facing row printed the change log's value: {redacted!r}",
    )
    # The rest of the group sees the record as start wrote it.
    for path, content in originals.items():
        path.write_bytes(content)


def _profiles(harness: Harness, report: Report) -> None:
    document = {
        "schema": "agentctl-profiles/v1",
        "profiles": {
            "astra-ultra": {
                "harness": "codex", "mode": "interactive", "model": "gpt-6-astra",
                "reasoning_effort": "ultra",
                "argv": ["--dangerously-enable-internet-mode", "--dangerously-bypass-approvals-and-sandbox"],
                "env": {"META_CODEX_AI_GATEWAY": "azure-codex-cyber:openai"},
            },
            "sol": {
                "harness": "codex", "mode": "interactive", "model": "gpt-5.6-sol",
                "reasoning_effort": "medium",
                "argv": ["--dangerously-enable-internet-mode", "--dangerously-bypass-approvals-and-sandbox"],
                "env": {"META_CODEX_AI_GATEWAY": "azure-codex-cyber:openai"},
            },
            "watermelon": {
                "harness": "muse", "mode": "interactive",
                "model": "kiki_gb300_mxfp8_6p2_840_nwr", "reasoning_effort": "ultra",
                "argv": ["--approval-mode=never"], "env": {},
            },
            "watermelon-exec": {
                "harness": "muse", "mode": "headless",
                "model": "kiki_gb300_mxfp8_6p2_840_nwr", "reasoning_effort": "ultra",
                "argv": ["--image=private-fixture.png"], "env": {},
            },
            "muse-literal": {
                "harness": "muse", "mode": "interactive", "reasoning_effort": "medium",
                "argv": [
                    "--trust-workspace",
                    '--meta-tag=literal $(unexpanded) "quotes"',
                    "--meta-tag=repeatable",
                    "--approval-mode=never",
                ],
                "env": {},
            },
            "codex-safe-config": {
                "harness": "codex", "mode": "interactive",
                "argv": ["--config=features.web_search=true", "--yolo"], "env": {},
            },
            # An explicit null agentcloud block means absent in both editions.
            "codex-null-cloud": {
                "harness": "codex", "mode": "interactive", "agentcloud": None,
                "argv": ["--yolo"],
            },
            # Launchable only by the Rust edition; both editions must list it identically and
            # its presence must not break any other profile in the file.
            "agentcloud-worker": {
                "harness": "agentcloud", "mode": "interactive", "model": "provider-model",
                "argv": ["--narration"], "env": {"TAB_SETTING": "private-tab-value"},
                "agentcloud": {"harness": "claude-code", "provision": True,
                               "envspec": "<envspec>", "purpose": "<purpose>",
                               "title": "{name}-{host}"},
            },
        },
    }
    expected = {
        "astra-ultra": ["--no-alt-screen", "--model", "gpt-6-astra", "--config",
                         "model_reasoning_effort=ultra", "--dangerously-enable-internet-mode",
                         "--dangerously-bypass-approvals-and-sandbox"],
        "sol": ["--no-alt-screen", "--model", "gpt-5.6-sol",
                "--config", "model_reasoning_effort=medium",
                "--dangerously-enable-internet-mode", "--dangerously-bypass-approvals-and-sandbox"],
        "watermelon": ["--model", "kiki_gb300_mxfp8_6p2_840_nwr", "--reasoning-effort", "ultra",
                        "--approval-mode=never"],
        "muse-literal": ["--reasoning-effort", "medium", "--trust-workspace",
                         '--meta-tag=literal $(unexpanded) "quotes"',
                         "--meta-tag=repeatable", "--approval-mode=never"],
        "codex-safe-config": ["--no-alt-screen", "--config=features.web_search=true", "--yolo"],
    }
    for profile in ("astra-ultra", "sol", "watermelon", "muse-literal", "codex-safe-config"):
        case = harness.case(f"primary-profile-{profile}")
        for root in (case.python_root, case.rust_root):
            init_case_repository(root)
            (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700)
            config = directory / "profiles.json"
            config.write_text(json.dumps(document), encoding="utf-8")
            config.chmod(0o600)
        listed = _pair(harness, report, case, f"primary/profile/{profile}/list",
                       ("profiles", "--cwd", "<ROOT>"))
        for edition, outcome in zip(("python", "rust"), listed, strict=True):
            public = json.loads(outcome.stdout)
            serialized = json.dumps(public, sort_keys=True)
            report.require(
                f"primary/profile/{profile}/list-redaction/{edition}",
                "azure-codex-cyber:openai" not in serialized
                and "--dangerously-enable-internet-mode" not in serialized
                and "private-fixture.png" not in serialized
                and "private-tab-value" not in serialized
                and any(
                    item.get("name") == "codex-null-cloud" and "agentcloud" not in item
                    for item in public.get("profiles", [])
                )
                and any(
                    item.get("name") == "agentcloud-worker"
                    and item.get("requires_edition") == "rust"
                    and item.get("argv_count") == 1
                    and item.get("agentcloud") == {
                        "harness": "claude-code", "provision": True, "envspec": "<envspec>",
                        "purpose": "<purpose>", "workspace": None, "node_id": None,
                        "title": "{name}-{host}",
                    }
                    for item in public.get("profiles", [])
                )
                and any(
                    item.get("name") == "watermelon-exec"
                    and item.get("harness") == "muse"
                    and item.get("mode") == "headless"
                    and item.get("argv_count") == 1
                    and item.get("environment") == []
                    for item in public.get("profiles", [])
                ),
                f"safe profile metadata disclosed private values or omitted headless Muse: {public!r}",
            )
        python, rust = _pair(harness, report, case, f"primary/profile/{profile}/start", (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--profile", profile, *_COMMON,
        ), 2 if profile == "codex-safe-config" else 0)
        if profile == "codex-safe-config":
            # A raw --config profile cannot declare structured effort (the
            # loader refuses that combination), so its start is the shared
            # no-effort refusal and records nothing.
            report.require("primary/profile/codex-safe-config/no-record", all(
                not (root / "registry/agents/worker").exists()
                for root in (case.python_root, case.rust_root)),
                "refused safe-config start recorded an agent")
            continue
        status = _json(python)
        report.require(f"primary/profile/{profile}/recorded-policy", isinstance(status, dict)
                       and status.get("profile") == profile,
                       f"launch profile was not retained: {status!r}")
        report.require(f"primary/profile/{profile}/argv", all(
            _state(root).get("launch_arguments") == expected[profile]
            for root in (case.python_root, case.rust_root)
        ), "profile argv changed, split, or reordered")
        if profile == "astra-ultra":
            _set_record_status(harness, report, case)
        if profile == "sol":
            # The Rust start would contact a real agentcloud service, so only the Python
            # refusal is exercised here; the Rust launcher is covered by its own tests.
            python_refusal = harness._invoke_one(harness.python, case.python_root, (
                "start", "sub-cloud", "--cwd", "<ROOT>", "--workspace-id", "w1",
                "--profile", "agentcloud-worker", *_COMMON,
            ))
            report.require(
                "primary/profile/agentcloud/python-start-refusal",
                python_refusal.returncode == 2
                and "only the Rust edition of agentctl implements" in python_refusal.stderr
                and not (case.python_root / "registry" / "agents" / "sub-cloud").exists(),
                f"Python started or mis-refused a Rust-only agentcloud profile: {python_refusal!r}",
            )
        adapter = "herdr-pane" if profile in ("watermelon", "muse-literal") else "herdr"
        report.require(f"primary/profile/{profile}/adapter",
                       isinstance(status, dict) and status.get("adapter") == adapter,
                       f"profile selected wrong adapter: {status!r}")
        if profile == "watermelon":
            for edition, outcome in zip(("python", "rust"), (python, rust), strict=True):
                try:
                    raw_status = json.loads(outcome.stdout) if outcome.stdout else {}
                except ValueError:
                    raw_status = {}
                if not isinstance(raw_status, dict): raw_status = {}
                identity = raw_status.get("custom_process_identity")
                report.require(
                    f"primary/profile/watermelon/process-identity/{edition}",
                    isinstance(identity, dict)
                    and set(identity) == {
                        "version", "boot_id", "pid", "starttime_ticks",
                        "executable_device", "executable_inode",
                    }
                    and identity.get("version") == 1
                    and isinstance(identity.get("boot_id"), str)
                    and all(
                        isinstance(identity.get(field), int) and identity[field] > 0
                        for field in (
                            "pid", "starttime_ticks", "executable_device", "executable_inode",
                        )
                    ),
                    f"{edition} omitted the pinned custom process identity: {raw_status!r}",
                )
            report.require("primary/profile/watermelon/effective-effort",
                           isinstance(status, dict)
                           and status.get("effective_reasoning_effort") == "xhigh"
                           and status.get("startup_warning") == (
                               "reasoning effort ultra is not available "
                               "(gate ultra_reasoning_effort is closed); using xhigh"
                           ), f"Muse downgrade was hidden or misreported: {status!r}")
            # The synthesized ultra gate is part of the launch, not drift:
            # both editions must agree exactly that no drift stands (#1834).
            drift_outcomes = _pair(harness, report, case,
                                   "primary/profile/watermelon/status", (
                                       "status", "worker", *_COMMON,
                                   ))
            for edition, outcome in zip(("python", "rust"), drift_outcomes, strict=True):
                report.require(
                    f"primary/profile/watermelon/profile-drift/{edition}",
                    "profile_drift" not in json.loads(outcome.stdout),
                    f"{edition} reported drift for the synthesized ultra gate: {outcome!r}",
                )
            for root in (case.python_root, case.rust_root):
                executable = root / "fake-muse-runtime"
                replacement = root / "fake-muse-runtime.new"
                shutil.copyfile(sys.executable, replacement)
                replacement.chmod(0o700)
                os.replace(replacement, executable)
                process_id = _state(root).get("custom_pid")
                report.require(
                    f"primary/profile/watermelon/deleted-image/{root.parent.name}",
                    isinstance(process_id, int)
                    and os.readlink(f"/proc/{process_id}/exe").endswith(" (deleted)"),
                    "atomic replacement did not retain the old running executable inode",
                )
            _pair(harness, report, case, "primary/profile/watermelon/status-after-upgrade", (
                "status", "worker", *_COMMON,
            ))
            original_records = {
                root: json.loads(
                    (root / "registry/agents/worker/agent.json").read_text(encoding="utf-8")
                )
                for root in (case.python_root, case.rust_root)
            }
            mismatch_values: tuple[tuple[str, str, object], ...] = (
                ("pid", "pid", 1),
                ("starttime", "starttime_ticks", 1),
                ("boot", "boot_id", "ffffffff-ffff-ffff-ffff-ffffffffffff"),
                ("device", "executable_device", 1),
                ("inode", "executable_inode", 1),
            )
            for label, field, adjustment in mismatch_values:
                for root, original in original_records.items():
                    changed = json.loads(json.dumps(original))
                    if field == "boot_id":
                        changed["custom_process_identity"][field] = adjustment
                    else:
                        changed["custom_process_identity"][field] += adjustment
                    (root / "registry/agents/worker/agent.json").write_text(
                        json.dumps(changed), encoding="utf-8"
                    )
                _pair(
                    harness, report, case,
                    f"primary/profile/watermelon/refuse-{label}-status",
                    ("status", "worker", *_COMMON),
                )
                refused = harness.invoke(case, ("stop", "worker", *_COMMON))
                report.require(
                    f"primary/profile/watermelon/refuse-{label}-stop",
                    all(outcome.returncode == 69 for outcome in refused)
                    and all(
                        (root / "registry/agents/worker/agent.json").is_file()
                        and not _state(root).get("closed")
                        for root in (case.python_root, case.rust_root)
                    ),
                    f"{label} identity mismatch allowed pane retirement: {refused!r}",
                )
                for root, original in original_records.items():
                    (root / "registry/agents/worker/agent.json").write_text(
                        json.dumps(original), encoding="utf-8"
                    )
            _change(case, {"wrong_custom_process_group": True})
            _pair(
                harness, report, case,
                "primary/profile/watermelon/refuse-process-group-status",
                ("status", "worker", *_COMMON),
            )
            refused = harness.invoke(case, ("stop", "worker", *_COMMON))
            report.require(
                "primary/profile/watermelon/refuse-process-group-stop",
                all(outcome.returncode == 69 for outcome in refused)
                and all(
                    (root / "registry/agents/worker/agent.json").is_file()
                    and not _state(root).get("closed")
                    for root in (case.python_root, case.rust_root)
                ),
                f"foreground process-group mismatch allowed pane retirement: {refused!r}",
            )
            _change(case, {"wrong_custom_process_group": False})

            malformed_variants: tuple[tuple[str, str, object], ...] = (
                ("bool", "pid", True),
                ("overflow", "starttime_ticks", 1 << 64),
                ("zero-device", "executable_device", 0),
            )
            for label, field, value in malformed_variants:
                for root, original in original_records.items():
                    changed = json.loads(json.dumps(original))
                    changed["custom_process_identity"][field] = value
                    (root / "registry/agents/worker/agent.json").write_text(
                        json.dumps(changed), encoding="utf-8"
                    )
                _pair(
                    harness, report, case,
                    f"primary/profile/watermelon/malformed-{label}",
                    ("status", "worker", *_COMMON), 75,
                )
                for root, original in original_records.items():
                    (root / "registry/agents/worker/agent.json").write_text(
                        json.dumps(original), encoding="utf-8"
                    )
            # A key a newer agentctl added to the identity is ignored by both editions (#809
            # chat-bridge-json-forward-compat).
            for root, original in original_records.items():
                changed = json.loads(json.dumps(original))
                changed["custom_process_identity"]["unexpected"] = 1
                (root / "registry/agents/worker/agent.json").write_text(
                    json.dumps(changed), encoding="utf-8"
                )
            _pair(harness, report, case, "primary/profile/watermelon/identity-newer-key",
                  ("status", "worker", *_COMMON), 0)
            for root, original in original_records.items():
                (root / "registry/agents/worker/agent.json").write_text(
                    json.dumps(original), encoding="utf-8"
                )
            prompt = "Muse literal $(unexpanded) delivery\nsecond line"
            _pair(harness, report, case, "primary/profile/watermelon/send", (
                "send", "worker", prompt, "--message-id", "muse-first", *_COMMON,
            ))
            report.require("primary/profile/watermelon/pane-delivery",
                           all(_submitted(root) == [prompt]
                               and _state(root).get("paste_wrapped") is True
                               and (root / "registry/agents/worker/queue/processed/muse-first.json").is_file()
                               and not list((root / "registry/agents/worker/queue/inflight").glob("*.json"))
                               and not list((root / "registry/agents/worker/queue/failed").glob("*.json"))
                               for root in (case.python_root, case.rust_root)),
                           "Muse pane delivery lacked an exact post-Enter receipt")
            _change(case, {
                "custom_post_error": True, "custom_submitted": False, "custom_draft": "",
            })
            # No exact stdout comparison here (#1067
            # cross-differential-load-aware): the failure JSON's reason
            # depends on whether a redraw read lands before the 0.05
            # working expiry, so under load the editions can split the
            # reason while agreeing on the refusal. What is compared is
            # rc 76 from both, plus the quarantine asserted just below;
            # the 0.05 budget is meant to expire and keeps its literal.
            redraw_outcomes = harness.invoke(case, (
                "send", "worker", "must remain uncertain", "--message-id", "muse-error",
                "--working-timeout", "0.05", *_COMMON,
            ))
            report.require("primary/profile/watermelon/redraw-refusal",
                           all(outcome.returncode == 76 for outcome in redraw_outcomes),
                           f"expected rc 76; python={redraw_outcomes[0]!r} rust={redraw_outcomes[1]!r}")
            report.require("primary/profile/watermelon/redraw-quarantine", all(
                (root / "registry/agents/worker/queue/failed/muse-error.json").is_file()
                for root in (case.python_root, case.rust_root)
            ), "Muse draft/error redraw was incorrectly accepted as delivery")
            _change(case, {
                "custom_post_error": False, "custom_clear_without_submit": True,
                "custom_submitted": False, "custom_draft": "",
            })
            # Same split as redraw-refusal just above: rc 76 from both
            # editions, no exact failure-stdout comparison (#1067).
            _wait_for_queue_quiescence(case, report,
                                       "primary/profile/watermelon/repeated-quiescence")
            repeated_outcomes = harness.invoke(case, (
                "send", "worker", prompt, "--message-id", "muse-repeat",
                "--working-timeout", "0.05", *_COMMON,
            ))
            report.require("primary/profile/watermelon/repeated-redraw",
                           all(outcome.returncode == 76 for outcome in repeated_outcomes),
                           f"expected rc 76; python={repeated_outcomes[0]!r} rust={repeated_outcomes[1]!r}")
            report.require("primary/profile/watermelon/repeated-quarantine", all(
                (root / "registry/agents/worker/queue/failed/muse-repeat.json").is_file()
                for root in (case.python_root, case.rust_root)
            ), "an old identical transcript entry was mistaken for a new submission")
        if profile not in ("watermelon", "muse-literal"):
            expected_environment = (
                ["META_CODEX_AI_GATEWAY=azure-codex-cyber:openai"]
                if profile in ("astra-ultra", "sol") else []
            )
            report.require(f"primary/profile/{profile}/environment", all(
                _state(root).get("tab_environment") == expected_environment
                for root in (case.python_root, case.rust_root)
            ), "profile environment changed or leaked")
        _pair(harness, report, case, f"primary/profile/{profile}/stop", (
            "stop", "worker", *_COMMON,
        ))


def _profile_resume(harness: Harness, report: Report) -> None:
    """A profile resumes the asserted conversation without changing its launch policy."""
    conversation = "11111111-1111-4111-8111-111111111111"
    literal_argument = '--meta-tag=literal $(unexpanded) "quotes"'
    literal_environment = 'PROFILE_SELECTOR=literal $(unexpanded) "quotes"'
    bypass = {"claude": "--dangerously-skip-permissions", "codex": "--yolo",
              "muse": "--approval-mode=never"}
    expected_arguments = {
        "claude": ["--resume", conversation, "--model", "selected-model", "--effort", "high", literal_argument,
                   "--dangerously-skip-permissions"],
        "codex": ["resume", conversation, "--no-alt-screen", "--model", "selected-model", "--config",
                  "model_reasoning_effort=high", literal_argument, "--yolo"],
        "muse": ["--model", "selected-model", "--reasoning-effort", "high", literal_argument,
                 "--approval-mode=never", "resume", conversation],
    }

    def configured_case(kind: str, scenario: str, *, raw: Sequence[str] | None = None) -> PairCase:
        case = harness.case(f"primary-profile-resume-{kind}-{scenario}", {
            "report_custom_session": True,
            **({"session_value_override": "wrong-conversation"} if scenario == "mismatch" else {}),
        })
        document = {
            "schema": "agentctl-profiles/v1",
            "profiles": {"local-policy": {
                "harness": kind, "mode": "interactive", "model": "selected-model",
                "reasoning_effort": "high", "argv": [literal_argument, bypass[kind]] if raw is None else list(raw),
                "env": {"PROFILE_SELECTOR": literal_environment.partition("=")[2]},
            }},
        }
        for root in (case.python_root, case.rust_root):
            init_case_repository(root)
            (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700)
            config = directory / "profiles.json"
            config.write_text(json.dumps(document), encoding="utf-8")
            config.chmod(0o600)
        return case

    for kind in ("claude", "codex", "muse"):
        selected = configured_case(kind, "selected")
        outcomes = _pair(harness, report, selected, f"primary/profile/resume/{kind}/start", (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", "--profile", "local-policy",
            "--resume", conversation, "--brief", "continue the saved conversation", *_COMMON,
        ))
        for edition, root, outcome in zip(
            ("python", "rust"), (selected.python_root, selected.rust_root), outcomes, strict=True,
        ):
            if outcome.returncode:
                continue
            value = _json(outcome)
            native = {
                "schema": "agentctl-native-session/v1", "agent": kind,
                "value": conversation, "source": "asserted",
            }
            # Only Claude's generated conversations are normalized to the
            # placeholder; other harnesses carry the caller-chosen id raw.
            shown_conversation = "<CONVERSATION_UUID>" if kind == "claude" else conversation
            shown_native = dict(native, value=shown_conversation)
            report.require(f"primary/profile/resume/{kind}/policy/{edition}",
                           isinstance(value, dict) and value.get("profile") == "local-policy"
                           and value.get("model") == "selected-model"
                           and value.get("reasoning_effort") == "high"
                           and value.get("cwd") == "<ROOT>" and value.get("mode") == "interactive"
                           and value.get("arguments") == _redacted(expected_arguments[kind])
                           and value.get("native_session") == shown_native
                           and value.get("resume") == shown_conversation
                           and value.get("session_agent") == kind and value.get("session_value") == shown_conversation
                           and value.get("environment_names") == ["PROFILE_SELECTOR"],
                           f"profile resume did not retain its conversation and policy: {value!r}")
            state = _state(root)
            report.require(f"primary/profile/resume/{kind}/launch/{edition}",
                           state.get("launch_arguments") == expected_arguments[kind]
                           and state.get("tab_environment") == [literal_environment]
                           and state.get("submitted") == ["continue the saved conversation"],
                           "the literal launch policy or startup brief changed")
        _pair(harness, report, selected, f"primary/profile/resume/{kind}/status", (
            "status", "worker", *_COMMON,
        ))
        _pair(harness, report, selected, f"primary/profile/resume/{kind}/list", ("list", *_COMMON))
        roots = (selected.python_root, selected.rust_root)
        before = {
            root: ((_state(root).get("calls")), (root / "registry/agents/worker/agent.json").read_bytes())
            for root in roots if (root / "registry/agents/worker/agent.json").exists()
        }
        _pair(harness, report, selected, f"primary/profile/resume/{kind}/occupied", (
            "start", "other-worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--profile", "local-policy", "--resume", conversation, *_COMMON,
        ), 75)
        report.require(f"primary/profile/resume/{kind}/occupied-atomic",
                       len(before) == 2 and all(
                           not (root / "registry/agents/other-worker").exists()
                           and _state(root).get("calls") == calls
                           and (root / "registry/agents/worker/agent.json").read_bytes() == record
                           for root, (calls, record) in before.items()
                       ), "an occupied conversation changed its owner or allocated a new tab")
        _pair(harness, report, selected, f"primary/profile/resume/{kind}/stop", (
            "stop", "worker", *_COMMON,
        ))

        mismatch = configured_case(kind, "mismatch")
        _pair(harness, report, mismatch, f"primary/profile/resume/{kind}/mismatch", (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--profile", "local-policy", "--resume", conversation, "--brief", "must never arrive", *_COMMON,
        ), 75)
        report.require(f"primary/profile/resume/{kind}/mismatch-no-brief",
                       all(not _submitted(root)
                           for root in (mismatch.python_root, mismatch.rust_root)),
                       "a startup brief reached a contradictory conversation")
        _retire_fixture_processes(mismatch, report)

        raw_selector = ("--resume", "other-conversation") if kind == "claude" else ("resume", "other-conversation")
        duplicate = configured_case(kind, "duplicate", raw=raw_selector)
        _pair(harness, report, duplicate, f"primary/profile/resume/{kind}/duplicate", (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--profile", "local-policy", "--resume", conversation, *_COMMON,
        ), 75)
        report.require(f"primary/profile/resume/{kind}/duplicate-atomic",
                       all(not (root / "registry").exists() and not _state(root).get("calls")
                           for root in (duplicate.python_root, duplicate.rust_root)),
                       "duplicate resume selectors allocated a registry or contacted Herdr")


def _skill_install(harness: Harness, report: Report) -> None:
    case = harness.case("primary-skill-install")
    first_python, first_rust = harness.invoke(case, ("skill", "install"))
    report.require("primary/skill/install", first_python.returncode == first_rust.returncode == 0
                   and _json_agree(first_python, first_rust, harness.same_edition),
                   f"skill install diverged: {first_python!r} {first_rust!r}")
    for root in (case.python_root, case.rust_root):
        paths = [
            root / "skill-homes/codex/agentctl/SKILL.md",
            root / "skill-homes/claude/agentctl/SKILL.md",
            root / "xdg-config/muse/skills/agentctl/SKILL.md",
        ]
        report.require(f"primary/skill/content/{root.parent.name}",
                       all(path.is_file() for path in paths)
                       and len({path.read_bytes() for path in paths}) == 1,
                       "not every harness received the same skill")
        calls = (root / "muse-skill-calls.jsonl").read_text(encoding="utf-8").splitlines()
        report.require(f"primary/skill/muse-native/{root.parent.name}", len(calls) == 1,
                       "Muse skill did not use its native managed installer exactly once")
    second_python, second_rust = harness.invoke(case, ("skill", "install"))
    report.require("primary/skill/idempotent", second_python.returncode == second_rust.returncode == 0
                   and _json_agree(second_python, second_rust, harness.same_edition)
                   and _json(second_python) == {"installed": [], "unchanged": ["codex", "claude", "muse"]},
                   f"second install was not idempotent: {second_python!r} {second_rust!r}")
    report.require("primary/skill/muse-idempotent-native", all(
        len((root / "muse-skill-calls.jsonl").read_text(encoding="utf-8").splitlines()) == 1
        for root in (case.python_root, case.rust_root)
    ), "idempotent Muse install needlessly invoked the native installer")
    for root in (case.python_root, case.rust_root):
        (root / "skill-homes/codex/agentctl/SKILL.md").write_text("owner customization\n", encoding="utf-8")
    refused = harness.invoke(case, ("skill", "install", "--harness", "codex"))
    report.require("primary/skill/divergent-refusal",
                   all(outcome.returncode == 75 for outcome in refused),
                   f"divergent skill was overwritten without force: {refused!r}")
    forced_python, forced_rust = harness.invoke(
        case, ("skill", "install", "--harness", "codex", "--force")
    )
    report.require("primary/skill/explicit-force",
                   forced_python.returncode == forced_rust.returncode == 0
                   and _json_agree(forced_python, forced_rust, harness.same_edition),
                   f"explicit skill replacement diverged: {forced_python!r} {forced_rust!r}")

    for root in (case.python_root, case.rust_root):
        (root / "xdg-config/muse/skills/agentctl/SKILL.md").write_text(
            "owner customization\n", encoding="utf-8"
        )
    refused = harness.invoke(case, ("skill", "install", "--harness", "muse"))
    report.require("primary/skill/muse-divergent-refusal",
                   all(outcome.returncode == 75 for outcome in refused)
                   and all(
                       (root / "xdg-config/muse/skills/agentctl/SKILL.md").read_text(
                           encoding="utf-8"
                       ) == "owner customization\n"
                       for root in (case.python_root, case.rust_root)
                   ), f"divergent managed Muse skill was overwritten: {refused!r}")
    forced_python, forced_rust = harness.invoke(
        case, ("skill", "install", "--harness", "muse", "--force")
    )
    report.require("primary/skill/muse-explicit-force",
                   forced_python.returncode == forced_rust.returncode == 0
                   and _json_agree(forced_python, forced_rust, harness.same_edition)
                   and all(
                       len((root / "muse-skill-calls.jsonl").read_text(
                           encoding="utf-8"
                       ).splitlines()) == 2
                       for root in (case.python_root, case.rust_root)
                   ), f"explicit managed Muse replacement diverged: {forced_python!r} {forced_rust!r}")

    symlink = harness.case("primary-skill-symlink")
    for root in (symlink.python_root, symlink.rust_root):
        destination = root / "skill-homes/codex/agentctl"
        destination.mkdir(parents=True, mode=0o700)
        (root / "outside-skill").write_text("outside\n", encoding="utf-8")
        (destination / "SKILL.md").symlink_to(root / "outside-skill")
    outcomes = harness.invoke(symlink, ("skill", "install", "--harness", "codex", "--force"))
    report.require("primary/skill/symlink-refusal",
                   all(outcome.returncode == 75 for outcome in outcomes)
                   and all((root / "outside-skill").read_text(encoding="utf-8") == "outside\n"
                           for root in (symlink.python_root, symlink.rust_root)),
                   f"skill symlink was followed: {outcomes!r}")

    muse_symlink = harness.case("primary-skill-muse-symlink")
    for root in (muse_symlink.python_root, muse_symlink.rust_root):
        outside = root / "outside-muse-skills"
        outside.mkdir(mode=0o700)
        destination = root / "xdg-config/muse"
        destination.mkdir(parents=True, mode=0o700)
        (destination / "skills").symlink_to(outside)
    outcomes = harness.invoke(
        muse_symlink, ("skill", "install", "--harness", "muse", "--force")
    )
    report.require("primary/skill/muse-symlink-refusal",
                   all(outcome.returncode == 75 for outcome in outcomes)
                   and all(not list((root / "outside-muse-skills").iterdir())
                           for root in (muse_symlink.python_root, muse_symlink.rust_root)),
                   f"Muse skill destination symlink was followed: {outcomes!r}")

    missing_muse = harness.case("primary-skill-muse-missing-executable")
    for root in (missing_muse.python_root, missing_muse.rust_root):
        (root / "fake-muse-skills").unlink()
    outcomes = harness.invoke(missing_muse, ("skill", "install", "--harness", "muse"))
    report.require("primary/skill/muse-missing-executable",
                   all(outcome.returncode == 75 for outcome in outcomes)
                   and all(not (root / "xdg-config/muse/skills").exists()
                           for root in (missing_muse.python_root, missing_muse.rust_root)),
                   f"missing Muse installer mutated configuration: {outcomes!r}")

    for variable, selected in (
        ("AGENTCTL_CODEX_SKILLS_DIR", "codex"),
        ("AGENTCTL_CLAUDE_SKILLS_DIR", "claude"),
        ("AGENTCTL_MUSE_BIN", "muse"),
        ("XDG_CONFIG_HOME", "muse"),
    ):
        empty = harness.case(
            f"primary-skill-empty-{variable.lower()}",
            {"empty_environment": [variable]},
        )
        outcomes = harness.invoke(empty, (
            "skill", "install", "--harness", selected,
        ))
        report.require(f"primary/skill/empty/{variable}",
                       all(outcome.returncode == 75 for outcome in outcomes),
                       f"empty environment override diverged or was accepted: {outcomes!r}")


def _profile_refusals(harness: Harness, report: Report) -> None:
    base = {"schema": "agentctl-profiles/v1", "profiles": {
        "worker": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "env": {}}
    }}
    for label in ("nonignored", "permissions", "symlink"):
        case = harness.case(f"primary-profile-refusal-{label}")
        for root in (case.python_root, case.rust_root):
            init_case_repository(root)
            if label != "nonignored":
                (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700)
            document = json.loads(json.dumps(base))
            target = directory / "profiles.json"
            if label == "symlink":
                real = directory / "real.json"
                real.write_text(json.dumps(document), encoding="utf-8")
                real.chmod(0o600)
                target.symlink_to(real.name)
            else:
                target.write_text(json.dumps(document), encoding="utf-8")
                target.chmod(0o644 if label == "permissions" else 0o600)
        outcomes = harness.invoke(case, ("profiles", "--cwd", "<ROOT>"))
        report.require(f"primary/profile/refusal/{label}",
                       all(outcome.returncode == 75 and "traceback" not in outcome.stderr.lower()
                           and "panicked" not in outcome.stderr.lower() for outcome in outcomes),
                       f"unsafe profile config was accepted or crashed: {outcomes!r}")

    overlap = harness.case("primary-profile-refusal-overlap")
    for root in (overlap.python_root, overlap.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        directory = root / ".agentctl"
        directory.mkdir(mode=0o700)
        config = directory / "profiles.json"
        config.write_text(json.dumps(base), encoding="utf-8")
        config.chmod(0o600)
    outcomes = harness.invoke(overlap, (
        "start", "worker", "--cwd", "<ROOT>", "--profile", "worker", "--model", "override",
        *FIXTURE_HERDR,
    ))
    report.require("primary/profile/refusal/precedence",
                   all(outcome.returncode == 2 for outcome in outcomes),
                   f"profile precedence was ambiguous: {outcomes!r}")
    direct_precedence = (
        ("model-short-attached", "codex", ("--model", "structured"), ("-mother-model",)),
        ("effort-config-attached", "codex", ("--reasoning-effort", "ultra"),
         ("--config=model_reasoning_effort=low",)),
        ("model-quoted-config-key", "codex", ("--model", "structured"),
         ('--config="model"="attacker"',)),
        ("effort-quoted-config-key", "codex", ("--reasoning-effort", "ultra"),
         ('--config="model_reasoning_effort"="low"',)),
        ("model-opaque-config", "codex", ("--model", "structured"),
         ("--config=sandbox_mode=read-only",)),
        ("codex-resume", "codex", ("--resume", "session-1"), ("resume",)),
        ("muse-resume", "muse", ("--resume", "session-1"), ("resume",)),
        ("claude-resume", "claude", ("--resume", "session-1"), ("--continue",)),
    )
    for label, kind, structured, raw in direct_precedence:
        case = harness.case(f"primary-direct-precedence-{label}")
        arguments = [
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--harness", kind, *structured,
        ]
        for item in raw:
            arguments.append(f"--harness-arg={item}")
        outcomes = harness.invoke(case, (*arguments, *_COMMON))
        report.require(f"primary/profile/refusal/direct-{label}",
                       all(outcome.returncode == 75 for outcome in outcomes),
                       f"direct launch precedence was ambiguous: {outcomes!r}")
        report.require(
            f"primary/profile/refusal/direct-{label}-atomic",
            all(not (root / "registry").exists()
                for root in (case.python_root, case.rust_root)),
            "rejected direct launch allocated registry state",
        )

    adopt_muse = harness.case("primary-adopt-muse-mismatched-harness")
    outcomes = harness.invoke(adopt_muse, (
        "adopt", "worker", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "muse", *_COMMON,
    ))
    report.require(
        "primary/adopt/muse-mismatched-harness",
        all(outcome.returncode == 75 for outcome in outcomes)
        and all(not (root / "registry/agents/worker").exists()
                for root in (adopt_muse.python_root, adopt_muse.rust_root)),
        f"a different harness was adopted as Muse: {outcomes!r}",
    )

    hostile_path = harness.case("primary-profile-hostile-path", {"hostile_path": True})
    for root in (hostile_path.python_root, hostile_path.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        directory = root / ".agentctl"
        directory.mkdir(mode=0o700)
        config = directory / "profiles.json"
        config.write_text(json.dumps(base), encoding="utf-8")
        config.chmod(0o600)
        hostile = root / "hostile-bin"
        hostile.mkdir(mode=0o700)
        fake_git = hostile / "git"
        fake_git.write_text(
            f"#!/bin/sh\ntouch {root / 'hostile-git-executed'}\nexit 0\n",
            encoding="utf-8",
        )
        fake_git.chmod(0o700)
    _pair(harness, report, hostile_path, "primary/profile/hostile-path", (
        "profiles", "--cwd", "<ROOT>",
    ))
    report.require("primary/profile/hostile-path-not-executed", all(
        not (root / "hostile-git-executed").exists()
        for root in (hostile_path.python_root, hostile_path.rust_root)
    ), "profile discovery executed Git from caller PATH")


def _workspace_retirement(harness: Harness, report: Report) -> None:
    """A record started before its project gained a mismatched workspace key stays manageable.

    The goal query names the fixture's goal transport. Without it both editions fall back to the
    default ``codex app-server proxy`` on PATH, which is the developer's real Codex CLI.
    """
    retirement = harness.case("primary-workspace-retirement")
    for root in (retirement.python_root, retirement.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        (root / ".agentctl").mkdir(mode=0o700)
    common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/.agentctl")
    _pair(harness, report, retirement, "primary/workspace/retirement/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common,
    ))
    for root in (retirement.python_root, retirement.rust_root):
        config = root / ".agentctl/profiles.json"
        config.write_text(json.dumps({
            "schema": "agentctl-profiles/v1",
            "profiles": {"broken": {"harness": "codex"}},
            "workspace": "required-label",
        }), encoding="utf-8")
        config.chmod(0o600)
    _pair(harness, report, retirement, "primary/workspace/retirement/status", (
        "status", "worker", *common,
    ))
    _pair(harness, report, retirement, "primary/workspace/retirement/attach", (
        "attach", "worker", *common,
    ))
    python, _ = _pair(harness, report, retirement, "primary/workspace/retirement/goal-query", (
        "goal", "worker", *_GOAL_COMMAND, *common,
    ))
    goal = _json(python)
    report.require(
        "primary/workspace/retirement/goal-query-native",
        isinstance(goal, dict) and goal.get("source") == "native"
        and goal.get("native_status") == "absent" and "native_error" not in goal,
        f"the goal query did not reach the fixture's native goal transport: {goal!r}",
    )
    _pair(harness, report, retirement, "primary/workspace/retirement/wait", (
        "wait", "worker", "--timeout", "0", *common,
    ))
    _pair(harness, report, retirement, "primary/workspace/retirement/stop", (
        "stop", "worker", *common,
    ))


def _workspace_policy(harness: Harness, report: Report) -> None:
    """Pin the paired CLI surface for the optional project workspace key."""
    base = {"schema": "agentctl-profiles/v1", "profiles": {
        "worker": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "env": {}}
    }}
    documents: dict[str, object] = {
        "valid": {"schema": "agentctl-profiles/v1", "profiles": {}, "workspace": "project"},
        "null": {"schema": "agentctl-profiles/v1", "profiles": {}, "workspace": None},
        "invalid": {"schema": "agentctl-profiles/v1", "profiles": {}, "workspace": " bad "},
    }
    for label, document in documents.items():
        case = harness.case(f"primary-workspace-{label}")
        for root in (case.python_root, case.rust_root):
            init_case_repository(root)
            (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700)
            config = directory / "profiles.json"
            config.write_text(json.dumps(document), encoding="utf-8")
            config.chmod(0o600)
        _pair(
            harness, report, case, f"primary/workspace/{label}/profiles",
            ("profiles", "--cwd", "<ROOT>"), 75 if label == "invalid" else 0,
        )

    malformed = harness.case("primary-workspace-malformed-unrelated-profile")
    for root in (malformed.python_root, malformed.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        directory = root / ".agentctl"
        directory.mkdir(mode=0o700)
        config = directory / "profiles.json"
        config.write_text(json.dumps({
            "schema": "agentctl-profiles/v1", "workspace": "project",
            "profiles": {"broken": {"harness": "codex"}},
        }), encoding="utf-8")
        config.chmod(0o600)
    _pair(harness, report, malformed, "primary/workspace/malformed/list", (
        "list", "--herdr-bin", "<HERDR>", "--registry", "<ROOT>/.agentctl",
    ))

    duplicate_workspace = harness.case("primary-workspace-duplicate-key")
    for root in (duplicate_workspace.python_root, duplicate_workspace.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        directory = root / ".agentctl"
        directory.mkdir(mode=0o700)
        config = directory / "profiles.json"
        config.write_text(
            '{"schema":"agentctl-profiles/v1","workspace":"first",'
            '"workspace":"second","profiles":{"broken":{"harness":"codex"}}}',
            encoding="utf-8",
        )
        config.chmod(0o600)
    _pair(
        harness, report, duplicate_workspace,
        "primary/workspace/duplicate-workspace-key",
        ("profiles", "--cwd", "<ROOT>"),
        75,
    )

    mismatch = harness.case("primary-workspace-explicit-mismatch")
    for root in (mismatch.python_root, mismatch.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        directory = root / ".agentctl"
        directory.mkdir(mode=0o700)
        config = directory / "profiles.json"
        config.write_text(json.dumps({
            "schema": "agentctl-profiles/v1",
            "profiles": {"broken": {"harness": "codex"}},
            "workspace": "required-label",
        }), encoding="utf-8")
        config.chmod(0o600)
    outcomes = harness.invoke(mismatch, _with_effort((
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--herdr-bin", "<HERDR>", "--registry", "<ROOT>/.agentctl",
    )))
    report.require(
        "primary/workspace/explicit-mismatch",
        all(outcome.returncode == 75 and "project configuration requires" in outcome.stderr
            for outcome in outcomes)
        and all(not (root / ".agentctl/agents/worker").exists()
                for root in (mismatch.python_root, mismatch.rust_root)),
        f"workspace mismatch diverged or allocated a record: {outcomes!r}",
    )

    _workspace_retirement(harness, report)

    move = harness.case("primary-workspace-move")
    for root in (move.python_root, move.rust_root):
        init_case_repository(root)
        (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        (root / ".agentctl").mkdir(mode=0o700)
    move_common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/.agentctl")
    _pair(harness, report, move, "primary/workspace/move/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        *move_common,
    ))
    for root in (move.python_root, move.rust_root):
        config = root / ".agentctl/profiles.json"
        config.write_text(json.dumps({
            "schema": "agentctl-profiles/v1",
            "workspace": "project-agents",
            "profiles": {},
        }), encoding="utf-8")
        config.chmod(0o600)
    _pair(harness, report, move, "primary/workspace/move/command", (
        "move", "worker", *move_common,
    ))
    _pair(harness, report, move, "primary/workspace/move/status", (
        "status", "worker", *move_common,
    ))
    report.require(
        "primary/workspace/move/identity",
        all(_state(root).get("pane_id") == "w-project:p1"
            and _state(root).get("workspace_id") == "w-project"
            for root in (move.python_root, move.rust_root)),
        "move did not commit the destination Herdr identity",
    )

    strict_documents = {
        "duplicate-json": (
            '{"schema":"agentctl-profiles/v1","profiles":{'
            '"worker":{"harness":"codex","mode":"interactive"},'
            '"worker":{"harness":"muse","mode":"interactive"}}}'
        ),
        "reserved-headless": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "muse", "mode": "headless",
                       "argv": ["--session-id=attacker"], "env": {}}
        }}),
        "headless-option-terminator": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "muse", "mode": "headless", "argv": ["--"], "env": {}}
        }}),
        "headless-secret-stdin": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "muse", "mode": "headless",
                       "argv": ["--api-key-stdin"], "env": {}}
        }}),
        "unsupported-combination": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "claude", "mode": "headless", "argv": [], "env": {}}
        }}),
        "unsupported-interactive-agy": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "agy", "mode": "interactive", "argv": [], "env": {}}
        }}),
        "unsupported-headless-codex-argv": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "headless",
                       "argv": ["--search"], "env": {}}
        }}),
        "unsupported-headless-codex-effort": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "headless",
                       "reasoning_effort": "high", "argv": [], "env": {}}
        }}),
        "unsupported-headless-agy-effort": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "agy", "mode": "headless",
                       "reasoning_effort": "high", "argv": [], "env": {}}
        }}),
        "unsupported-headless-environment": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "muse", "mode": "headless", "argv": [],
                       "env": {"ROUTING_SELECTOR": "route"}}
        }}),
        "codex-model-short-attached": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "model": "structured",
                       "argv": ["-mother-model"], "env": {}}
        }}),
        "codex-model-config-attached": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "model": "structured",
                       "argv": ['--config= model = "other"'], "env": {}}
        }}),
        "codex-effort-config-short": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "reasoning_effort": "ultra",
                       "argv": ['-c=model_reasoning_effort = "low"'], "env": {}}
        }}),
        "codex-effort-config-split": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "reasoning_effort": "ultra",
                       "argv": ["--config", ' model_reasoning_effort = "low"'], "env": {}}
        }}),
        "codex-model-config-quoted": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "model": "structured",
                       "argv": ["--config", '\"model\"=\"other\"'], "env": {}}
        }}),
        "codex-effort-config-quoted": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "reasoning_effort": "ultra",
                       "argv": ['-c"model_reasoning_effort"="low"'], "env": {}}
        }}),
        "codex-opaque-config-profile": json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
            "worker": {"harness": "codex", "mode": "interactive", "model": "structured",
                       "argv": ["-powner-defaults"], "env": {}}
        }}),
        "oversized": json.dumps(base) + (" " * (256 * 1024)),
    }
    for label, content in strict_documents.items():
        case = harness.case(f"primary-profile-strict-{label}")
        for root in (case.python_root, case.rust_root):
            init_case_repository(root)
            (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
            directory = root / ".agentctl"
            directory.mkdir(mode=0o700)
            config = directory / "profiles.json"
            config.write_text(content, encoding="utf-8")
            config.chmod(0o600)
        outcomes = harness.invoke(case, ("profiles", "--cwd", "<ROOT>"))
        report.require(f"primary/profile/strict/{label}",
                       all(outcome.returncode == 75 for outcome in outcomes),
                       f"ambiguous or unbounded profile was accepted: {outcomes!r}")

    missing = harness.case(
        "primary-custom-missing",
        {"missing_custom_executable": True, "empty_shell": True},
    )
    outcomes = harness.invoke(missing, _with_effort((
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "muse", *_COMMON,
    )))
    # The launch preflight (#3402): a pane harness nothing resolves
    # refuses by name in both editions before a slot query, a Herdr
    # call or a record, so the dead record that used to poison list
    # and doctor never stands. The launches below that really start
    # and then fail keep theirs, which is the distinction the
    # preflight draws.
    report.require("primary/custom/missing-executable",
                   all(outcome.returncode == 75
                   and "cannot inspect muse executable <ROOT>/missing-muse: "
                       "No such file or directory (os error 2)" in outcome.stderr
                       for outcome in outcomes),
                   f"missing custom executable was not refused alike: {outcomes!r}")
    report.require("primary/custom/missing-executable-stood-nothing",
                   all(not (root / "registry/agents/worker").exists()
                       and not _state(root).get("calls")
                       and not _state(root).get("closed")
                       for root in (missing.python_root, missing.rust_root)),
                   "a missing harness left a record or a Herdr call behind")
    _pair(harness, report, missing, "primary/custom/missing-executable-stop",
          ("stop", "worker", *_COMMON), expected=75)
    listed, _ = _pair(harness, report, missing,
                      "primary/custom/missing-executable-list", ("list", *_COMMON))
    report.require("primary/custom/missing-executable-list-empty",
                   _json(listed) == [],
                   f"list tripped over a lane nothing started: {listed!r}")
    diagnosed, _ = _pair(harness, report, missing,
                         "primary/custom/missing-executable-doctor", ("doctor", *_COMMON))
    document = _json(diagnosed)
    report.require("primary/custom/missing-executable-doctor-clean",
                   isinstance(document, dict) and document.get("clean") is True
                   and document.get("records") == [],
                   f"doctor tripped over a lane nothing started: {diagnosed!r}")
    _pair(harness, report, missing, "primary/custom/missing-executable-status",
          ("status", "worker", *_COMMON), expected=75)
    # A bare revive of a stopped lane (#3402): stop archived the
    # record, so both editions name --archived instead of calling the
    # lane unknown -- Python says which edition runs that flag, since
    # the archived revive itself is Rust's -- and neither restores
    # anything by naming it. The registry a stop leaves has its agents
    # directory, which is what makes the absence proved.
    for root in (missing.python_root, missing.rust_root):
        (root / "registry/agents").mkdir(parents=True, mode=0o700, exist_ok=True)
        archive = root / "registry/archive/worker-0123456789abcdef"
        archive.mkdir(parents=True, mode=0o700)
        (archive / "agent.json").write_text("{}", encoding="utf-8")
    for arguments in (("revive", "worker"), ("revive", "worker", "--dry-run")):
        outcomes = harness.invoke(missing, (*arguments, *_COMMON))
        phase = "dry-run" if "--dry-run" in arguments else "real"
        report.require(
            f"primary/custom/revive-archived-hint-{phase}",
            all(outcome.returncode == 75
                and "has no live record, but stop archived one" in outcome.stderr
                and "`agentctl revive worker --archived`" in outcome.stderr
                and "restore the newest archived generation" in outcome.stderr
                for outcome in outcomes)
            and all((root / "registry/archive/worker-0123456789abcdef").is_dir()
                    and not (root / "registry/agents/worker").exists()
                    for root in (missing.python_root, missing.rust_root)),
            f"a bare revive didn't name the archived flag alike: {outcomes!r}")

    # The same archive beside no agents directory (#3402): an
    # unlisted registry proves no absence, because a mount that
    # isn't up yet looks exactly like it, so neither edition may
    # name --archived or call the lane unknown. Both give the
    # unproved refusal instead, dry run included.
    unproved = harness.case("primary-revive-unproved")
    for root in (unproved.python_root, unproved.rust_root):
        (root / "registry").mkdir(mode=0o700)
        archive = root / "registry/archive/worker-0123456789abcdef"
        archive.mkdir(parents=True, mode=0o700)
        (archive / "agent.json").write_text("{}", encoding="utf-8")
    for arguments in (("revive", "worker"), ("revive", "worker", "--dry-run")):
        outcomes = harness.invoke(unproved, (*arguments, *_COMMON))
        phase = "dry-run" if "--dry-run" in arguments else "real"
        report.require(
            f"primary/custom/revive-unproved-{phase}",
            all(outcome.returncode == 75
                and "is not proved" in outcome.stderr
                and "the agents directory" in outcome.stderr
                and "--archived" not in outcome.stderr
                for outcome in outcomes)
            and all((root / "registry/archive/worker-0123456789abcdef").is_dir()
                    and not (root / "registry/agents").exists()
                    for root in (unproved.python_root, unproved.rust_root)),
            f"an unlisted registry's revive diverged: {outcomes!r}")

    wrong_process = harness.case(
        "primary-custom-wrong-process", {"wrong_custom_process": True}
    )
    outcomes = harness.invoke(wrong_process, _with_effort((
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "muse", "--startup-timeout", "0.05", *_COMMON,
    )))
    report.require("primary/custom/exact-process",
                   all(outcome.returncode == 75 and "foreground process" in outcome.stderr
                       for outcome in outcomes),
                   f"lookalike custom process was accepted: {outcomes!r}")
    stopped = harness.invoke(wrong_process, ("stop", "worker", *_COMMON))
    report.require("primary/custom/exact-process-retained",
                   all(outcome.returncode == 69 for outcome in stopped)
                   and all((root / "registry/agents/worker/agent.json").is_file()
                           and not _state(root).get("closed")
                           for root in (wrong_process.python_root, wrong_process.rust_root)),
                   f"unobserved wrong-process launch was incorrectly retired: {stopped!r}")
    _retire_fixture_processes(wrong_process, report)

    wrong_identity = harness.case(
        "primary-custom-wrong-kernel-identity", {"wrong_custom_process_identity": True}
    )
    outcomes = harness.invoke(wrong_identity, _with_effort((
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "muse", "--startup-timeout", "0.05", *_COMMON,
    )))
    report.require("primary/custom/kernel-process-identity",
                   all(outcome.returncode == 75 and "foreground process" in outcome.stderr
                       for outcome in outcomes),
                   f"self-reported executable bypassed kernel identity: {outcomes!r}")
    stopped = harness.invoke(wrong_identity, ("stop", "worker", *_COMMON))
    report.require("primary/custom/kernel-process-retained",
                   all(outcome.returncode == 69 for outcome in stopped)
                   and all((root / "registry/agents/worker/agent.json").is_file()
                           and not _state(root).get("closed")
                           for root in (wrong_identity.python_root, wrong_identity.rust_root)),
                   f"unobserved wrong-kernel launch was incorrectly retired: {stopped!r}")
    _retire_fixture_processes(wrong_identity, report)

    # The dialog as Muse draws it: question, cursor option block, no
    # composer (#2969: both editions require dialog evidence, not the
    # bare phrase, so the fixture draws the real shape).
    trust = harness.case(
        "primary-muse-trust",
        {"screen": "Do you trust this workspace?\n❯ Yes\n  No\n"},
    )
    outcomes = harness.invoke(trust, _with_effort((
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "muse", *_COMMON,
    )))
    report.require("primary/muse/trust-refusal",
                   all(outcome.returncode == 75 and "trust prompt" in outcome.stderr
                       and _submitted(root) == []
                       for outcome, root in zip(outcomes, (trust.python_root, trust.rust_root), strict=True)),
                   f"Muse trust prompt was accepted or mutated: {outcomes!r}")
    stopped = harness.invoke(trust, ("stop", "worker", *_COMMON))
    report.require("primary/muse/failed-start-cleanup",
                   all(outcome.returncode == 0 for outcome in stopped)
                   and all(_state(root).get("closed_panes") == [_fixture_identity(root)[0]]
                           and not (root / "registry/agents/worker").exists()
                           and len(list((root / "registry/archive").iterdir())) == 1
                           for root in (trust.python_root, trust.rust_root)),
                   f"retained failed Muse launch was not safely stoppable: {stopped!r}")

    exited = harness.case("primary-muse-exit-after-send-text")
    if _start(
        harness, report, exited, "primary/muse/exit-after-send-text/start",
        "--harness", "muse",
    ):
        _change(exited, {"custom_exit_after_send_text": True})
        outcomes = harness.invoke(exited, (
            "send", "worker", "must never reach a replacement shell",
            "--message-id", "exit-race", *_COMMON,
        ))
        report.require(
            "primary/muse/exit-after-send-text/no-enter",
            all(outcome.returncode == 76 for outcome in outcomes)
            and all(
                _state(root).get("custom_submitted") is False
                and _submitted(root) == []
                and (root / "registry/agents/worker/queue/failed/exit-race.json").is_file()
                for root in (exited.python_root, exited.rust_root)
            ),
            f"Muse exit between text and Enter submitted to a replacement: {outcomes!r}",
        )
        _retire_fixture_processes(exited, report)


def _herdr_093_compatibility(harness: Harness, report: Report) -> None:
    """Exercise the 0.9.3 startup envelope and missing optional process argv."""
    unknown: dict[str, object] = {
        "status": "unknown", "startup_timeout": True, "empty_shell": True,
        "codex_footer": "  model default · /work/project",
        "foreground_argv_mode": "missing",
    }
    case = harness.case("primary-herdr-093-codex", unknown)
    # Success-expecting start (#1249 cross-differentials-robust): no
    # harness budget is passed, so the product default (30 s) bounds the
    # wait on fixture state. The removed calibration scaled a 0.1 s
    # nominal by measured spawn latency; verdicts now depend only on
    # the startup proof outcome, never on host spawn speed.
    started, _ = _pair(harness, report, case, "primary/herdr-093/codex/start", (
        "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--brief", "compatibility brief", *_COMMON,
    ))
    status = _json(started)
    report.require("primary/herdr-093/codex/raw-status-and-once",
                   isinstance(status, dict) and status.get("lifecycle") == "running"
                   and status.get("agent_status") == "unknown"
                   and all(_submission_count(root, _ORIENTATION_WORKER + "\n\ncompatibility brief") == 1
                           and sum(call[:2] == ["agent", "start"]
                                   for call in _fixture_calls(root)) == 1
                           for root in (case.python_root, case.rust_root)),
                   f"unknown Codex was relabeled, relaunched, or lost its brief: {status!r}")
    if started.returncode == 0:
        _change(case, {"composer_busy": True})
        _pair(harness, report, case, "primary/herdr-093/codex/busy-pending", (
            "send", "worker", "compatibility follow-up", "--message-id", "compat-next",
            "--ready-timeout", "0", *_COMMON,
        ), 75)
        _pair(harness, report, case, "primary/herdr-093/codex/busy-drain", (
            "drain", "worker", "--ready-timeout", "0", *_COMMON,
        ), 75)
        report.require("primary/herdr-093/codex/busy-no-input", all(
            _submission_count(root, "compatibility follow-up") == 0
            and (root / "registry/agents/worker/queue/inbox/compat-next.json").is_file()
            for root in (case.python_root, case.rust_root)),
            "an unknown busy composer received a queued follow-up")
        _change(case, {"composer_busy": False})
        _pair(harness, report, case, "primary/herdr-093/codex/idle-drain", (
            "drain", "worker", "--ready-timeout", "0", *_COMMON,
        ))
        report.require("primary/herdr-093/codex/drain-once", all(
            _submission_count(root, "compatibility follow-up") == 1
            and (root / "registry/agents/worker/queue/processed/compat-next.json").is_file()
            for root in (case.python_root, case.rust_root)),
            "idle unknown Codex did not acknowledge the queued follow-up exactly once")
        _pair(harness, report, case, "primary/herdr-093/codex/stop", (
            "stop", "worker", *_COMMON,
        ))
    else:
        _retire_fixture_processes(case, report)

    refused: tuple[tuple[str, Mapping[str, object]], ...] = (
        ("busy", {"composer_busy": True}),
        ("hidden-interrupt", {"composer_busy": True, "codex_activity": "• Exploring (7s)"}),
        ("padded-hidden-interrupt", {"composer_busy": True,
                                    "codex_activity": "Working (7s)   "}),
        ("annotated-hidden-interrupt", {"composer_busy": True,
                                       "codex_activity": "Processing inputs (7s) · command (background)"}),
        ("remapped-interrupt", {"composer_busy": True,
                               "codex_activity": "• Exploring (1m 2s • Ctrl+c to interrupt)"}),
        ("queued-turn", {"composer_busy": True,
                         "codex_activity": "• Messages to be submitted at end of turn"}),
        ("grouped-menu", {"composer_busy": True,
                          "codex_activity": "All Results   Filesystem Only   Plugins"}),
        ("draft", {"composer_draft": "operator draft"}),
        ("unrecognized-footer", {"codex_footer": "unrecognized screen"}),
        ("terminal-swap", {"terminal_on_visible_read": "term-replacement"}),
        ("other-error", {"startup_error": {
            "id": "cli:agent:start", "error": {
                "code": "agent_not_ready", "message": "timed out waiting for agent startup",
            },
        }}),
        ("wrong-id", {"startup_error": {
            "id": "cli:request", "error": {
                "code": "timeout", "message": "timed out waiting for agent startup",
            },
        }}),
    )
    for label, overrides in refused:
        failed = harness.case(f"primary-herdr-093-codex-{label}", {**unknown, **overrides})
        _pair(harness, report, failed, f"primary/herdr-093/codex/refuse-{label}", (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--startup-timeout", "0.1", "--brief", "must remain unsent", *_COMMON,
        ), 75)
        report.require(f"primary/herdr-093/codex/refuse-{label}-atomic", all(
            _submitted(root) == []
            and sum(call[:2] == ["agent", "start"]
                    for call in _fixture_calls(root)) == 1
            and json.loads((root / "registry/agents/worker/agent.json").read_text(
                encoding="utf-8")).get("lifecycle") == "launch_failed"
            for root in (failed.python_root, failed.rust_root)),
            f"{label} caused a startup retry, input, or a running record")
        _retire_fixture_processes(failed, report)

    for mode in ("missing", "null", "empty"):
        muse = harness.case(f"primary-herdr-093-muse-{mode}", {
            "foreground_argv_mode": mode,
        })
        if _start(harness, report, muse, f"primary/herdr-093/muse/{mode}/start",
                  "--harness", "muse"):
            report.require(f"primary/herdr-093/muse/{mode}/kernel-pin", all(
                _valid_foreign_shell_identity(json.loads(
                    (root / "registry/agents/worker/agent.json").read_text(encoding="utf-8")
                ).get("custom_process_identity"))
                for root in (muse.python_root, muse.rust_root)),
                "missing argv discarded the custom harness kernel identity")
            _pair(harness, report, muse, f"primary/herdr-093/muse/{mode}/send", (
                "send", "worker", "optional argv delivery", "--message-id", "optional-argv",
                *_COMMON,
            ))
            report.require(f"primary/herdr-093/muse/{mode}/receipt", all(
                _submission_count(root, "optional argv delivery") == 1
                and _state(root).get("paste_wrapped") is True
                and (root / "registry/agents/worker/queue/processed/optional-argv.json").is_file()
                for root in (muse.python_root, muse.rust_root)),
                "missing argv bypassed verified Muse delivery")
            _pair(harness, report, muse, f"primary/herdr-093/muse/{mode}/stop", (
                "stop", "worker", *_COMMON,
            ))
        else:
            _retire_fixture_processes(muse, report)

    malformed: tuple[tuple[str, Mapping[str, object]], ...] = (
        ("wrong-kernel", {"foreground_argv_mode": "missing",
                          "wrong_custom_process_identity": True}),
        ("argv-object", {"foreground_argv_override": {"0": "muse"}}),
        ("argv-nonstring", {"foreground_argv_override": ["muse", 42]}),
        ("argv-empty-first", {"foreground_argv_override": [""]}),
    )
    for label, state in malformed:
        failed = harness.case(f"primary-herdr-093-muse-{label}", state)
        outcomes = harness.invoke(failed, _with_effort((
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--harness", "muse", "--startup-timeout", "0.05", *_COMMON,
        )))
        # No cross-edition rc equality here (#1067
        # cross-differential-load-aware): whether the malformed argv is
        # read before the 0.05 startup expiry decides 69 vs 75, so load
        # splits the failure class per edition without splitting the
        # refusal - each edition must still refuse with launch_failed.
        report.require(f"primary/herdr-093/muse/refuse-{label}",
                       all(outcome.returncode in (69, 75) for outcome in outcomes)
                       and all(_submitted(root) == []
                               and json.loads((root / "registry/agents/worker/agent.json").read_text(
                                   encoding="utf-8")).get("lifecycle") == "launch_failed"
                               for root in (failed.python_root, failed.rust_root)),
                       f"{label} became a verified Muse launch: {outcomes!r}")
        _retire_fixture_processes(failed, report)


def _muse_adoption(harness: Harness, report: Report) -> None:
    """A foreign Muse keeps its runtime and shares verified composer delivery."""
    failures: tuple[tuple[str, Mapping[str, object]], ...] = (
        ("missing-process", {"custom_identity_hidden": True}),
        ("wrong-process-group", {"wrong_custom_process_group": True}),
        ("missing-terminal", {"terminal_id": ""}),
    )
    for label, overrides in failures:
        refused = harness.case(f"primary-muse-adoption-{label}", {
            "harness": "muse", "custom_reported": True, "report_custom_session": True,
            "foreground_argv_mode": "missing", **overrides,
        })
        for root in (refused.python_root, refused.rust_root):
            subprocess.run([
                str(root / "fake-herdr"), "pane", "run", _fixture_identity(root)[0],
                shlex.join([str(root / "fake-muse-runtime")]),
            ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        _pair(harness, report, refused, f"primary/adopt/muse/refuse-{label}", (
            "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
            "--cwd", "<ROOT>", "--harness", "muse", "--session", "session-1", *_COMMON,
        ), 75)
        report.require(f"primary/adopt/muse/refuse-{label}-atomic", all(
            not (root / "registry/agents/foreign").exists()
            and not _state(root).get("closed")
            and not any(call[:2] in (["agent", "prompt"], ["pane", "send-text"],
                                     ["pane", "send-keys"], ["pane", "report-agent"],
                                     ["agent", "rename"], ["tab", "rename"])
                        for call in _fixture_calls(root))
            for root in (refused.python_root, refused.rust_root)),
            "unanchored Muse adoption saved a record or changed the foreign runtime")
        _retire_fixture_processes(refused, report)
    for label, with_session in (("native-session", True), ("sessionless", False)):
        case = harness.case(f"primary-muse-adoption-{label}", {
            "harness": "muse", "custom_reported": True,
            "report_custom_session": with_session, "foreground_argv_mode": "missing",
        })
        for root in (case.python_root, case.rust_root):
            subprocess.run([
                str(root / "fake-herdr"), "pane", "run", _fixture_identity(root)[0],
                shlex.join([str(root / "fake-muse-runtime")]),
            ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        session = ("--session", "session-1") if with_session else ()
        adopted, _ = _pair(harness, report, case, f"primary/adopt/muse/{label}/register", (
            "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
            "--cwd", "<ROOT>", "--harness", "muse", *session, *_COMMON,
        ))
        record = _json(adopted)
        report.require(f"primary/adopt/muse/{label}/anchors", isinstance(record, dict)
                       and record.get("adapter") == "herdr-foreign"
                       and isinstance(record.get("harness_identity"), dict)
                       and _valid_foreign_shell_identity(record.get("foreign_shell_identity"))
                       and all(json.loads((root / "registry/agents/foreign/agent.json").read_text(
                           encoding="utf-8")).get("custom_process_identity") is None
                           for root in (case.python_root, case.rust_root)),
                       f"adoption changed ownership or omitted mandatory Muse pins: {record!r}")
        if adopted.returncode != 0:
            _retire_fixture_processes(case, report)
            continue
        _pair(harness, report, case, f"primary/adopt/muse/{label}/send", (
            "send", "foreign", "foreign Muse literal mentions Auto-review\nsecond line",
            "--message-id", "foreign-muse",
            *_COMMON,
        ))
        report.require(f"primary/adopt/muse/{label}/guarded-receipt", all(
            _submission_count(root, "foreign Muse literal mentions Auto-review\nsecond line") == 1
            and _state(root).get("paste_wrapped") is True
            and (root / "registry/agents/foreign/queue/processed/foreign-muse.json").is_file()
            and not any(call[:2] in (["agent", "prompt"], ["pane", "report-agent"],
                                     ["agent", "rename"], ["tab", "rename"])
                        for call in _fixture_calls(root))
            for root in (case.python_root, case.rust_root)),
            "foreign Muse bypassed staged input or changed runtime ownership")
        _change(case, {"custom_permission": "YOLO", "custom_submitted": False,
                       "custom_draft": ""})
        # Owner-directed: an adopted Muse pane takes input whatever its footer's approval mode,
        # so an adopted coordinator in YOLO, the owner's normal launch mode, still receives
        # messages, through the same staged-editor and on-screen submission proofs.
        _pair(harness, report, case, f"primary/adopt/muse/{label}/yolo-delivery", (
            "send", "foreign", "an adopted YOLO pane takes input", "--message-id",
            "foreign-yolo", "--ready-timeout", "0", *_COMMON,
        ))
        report.require(f"primary/adopt/muse/{label}/yolo-input", all(
            _submission_count(root, "an adopted YOLO pane takes input") == 1
            and (root / "registry/agents/foreign/queue/processed/foreign-yolo.json").is_file()
            for root in (case.python_root, case.rust_root)),
            "foreign Muse delivery refused a YOLO footer")
        _change(case, {"custom_permission": "Auto-review", "custom_submitted": False,
                       "custom_draft": "", "fixture_shell_pid": harness.replacement_shell.pid})
        outcomes = harness.invoke(case, ("send", "foreign", "must not cross shell generation",
                                         "--message-id", "foreign-replacement", *_COMMON))
        report.require(f"primary/adopt/muse/{label}/shell-replacement-refusal",
                       all(outcome.returncode == 75 for outcome in outcomes)
                       and all(_submission_count(root, "must not cross shell generation") == 0
                               for root in (case.python_root, case.rust_root)),
                       f"foreign Muse input crossed a shell generation: {outcomes!r}")
        _change(case, {"fixture_shell_pid": harness.fixture_shell.pid})
        stopped, _ = _pair(harness, report, case, f"primary/adopt/muse/{label}/unregister", (
            "stop", "foreign", *_COMMON,
        ))
        result = _json(stopped)
        report.require(f"primary/adopt/muse/{label}/runtime-preserved",
                       isinstance(result, dict) and result.get("runtime_preserved") is True
                       and all(not _state(root).get("closed")
                               and not (root / "registry/agents/foreign").exists()
                               and len(list((root / "registry/archive").glob("*/agent.json"))) == 1
                               for root in (case.python_root, case.rust_root)),
                       f"foreign Muse unregister closed or discarded its runtime: {result!r}")
        _retire_fixture_processes(case, report)


def _muse14_status(harness: Harness, report: Report) -> None:
    """Muse 1.4 frames read as idle, staged or working alike; a paused goal reads idle and takes input.

    A headerless frame with no progress row is idle proof even when Herdr
    says working (#2838): the busy-headerless case is that disagreement.
    """
    case = harness.case("primary-muse14-status", {
        "harness": "muse", "custom_reported": True, "report_custom_session": True,
        "foreground_argv_mode": "missing",
    })
    for root in (case.python_root, case.rust_root):
        subprocess.run([
            str(root / "fake-herdr"), "pane", "run", _fixture_identity(root)[0],
            shlex.join([str(root / "fake-muse-runtime")]),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    adopted, _ = _pair(harness, report, case, "primary/muse14/adopt", (
        "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "muse", "--session", "session-1", *_COMMON,
    ))
    if adopted.returncode != 0:
        _retire_fixture_processes(case, report)
        return
    divider, footer = "─" * 40 + "\n", "kiki · xhigh · /work · YOLO\n"
    idle = f"old transcript\n{divider}❯\n{divider}{footer}"
    staged, paused = idle.replace("❯\n", "❯ owner draft\n"), idle.replace(footer, "Goal (paused)\n" + footer)
    headed = "Muse Code 1.4.0\n" + paused.replace("YOLO", "Auto-review")
    headed_staged = "Muse Code 1.4.0\n" + staged.replace("YOLO", "Auto-review")
    collapsed = idle.replace(divider, "── ctrl+o to expand " + "─" * 20 + "\n", 1)
    # A settings notice printed at an empty editor's cursor wraps over the
    # bottom rule (#3412 agentctl-muse-settings-notice): one rule is left,
    # and both editions must still read the finished pane as idle.
    notice = ("tbh: cannot read /home/user/.config/muse/settings.json: Permission "
              "denied (os error 13); continuing with optional network features and "
              "plugins disabled; settings changes will not be saved")
    joined = f"❯ {notice}" + "─" * 115
    settings_notice = ("old transcript\n" + "── ctrl+o to expand " + "─" * 132
                       + f"\n{joined}\n" + footer)
    settings_split = settings_notice.replace(joined, joined[:152] + "\n" + joined[152:])
    # Muse's clipboard-less image-paste ghost (#3412): the intact
    # 152-column frame read staged in the plain status read while the
    # terminal host said done, and real words after the ghost stay staged.
    image_hint = ("old transcript\n" + "── ctrl+o to expand " + "─" * 132
                  + "\n❯ Paste an image file path or URL into the prompt\n"
                  + "─" * 152 + "\n" + footer)
    image_draft = image_hint.replace("into the prompt\n", "into the prompt please\n")
    frames = (("idle", "done", idle, "idle"), ("staged", "done", staged, "staged"),
              ("paused", "done", paused, "idle"), ("echo", "done", "Goal (paused)\n" + idle, "idle"),
              ("busy-headerless", "working", paused, "idle"), ("busy-headed", "working", headed, "idle"),
              ("headed-paused", "done", headed, "idle"), ("headed-staged", "idle", headed_staged, "staged"), ("collapsed-rule", "done", collapsed, "idle"),
              ("settings-notice", "done", settings_notice, "idle"),
              ("settings-notice-split", "working", settings_split, "idle"),
              ("image-paste-hint", "done", image_hint, "idle"),
              ("image-paste-draft", "done", image_draft, "staged"))
    for label, status, screen, expected in frames:
        _change(case, {"status": status, "screen": screen})
        outcomes = _pair(harness, report, case, f"primary/muse14/{label}/status",
                         ("status", "foreign", *_COMMON))
        report.require(f"primary/muse14/{label}/agent-status", all(
            isinstance(value := _json(outcome), dict) and value.get("agent_status") == expected
            for outcome in outcomes), f"expected {expected}: {outcomes!r}")
    # Only a staged editor is held here: a paused goal reads idle (above) and takes
    # input, which the unit fakes that reflect typing prove (#734
    # chat-status-disagreement); this fixture's static frame cannot show a paste.
    _change(case, {"status": "done", "screen": headed_staged})
    _pair(harness, report, case, "primary/muse14/staged/held", (
        "send", "foreign", "held while staged", "--message-id", "0-muse14-staged",
        "--ready-timeout", "0", *_COMMON,
    ), 75)
    for root in (case.python_root, case.rust_root):
        path = root / "registry/agents/foreign/queue/inbox" / "0-muse14-staged.json"
        document = json.loads(path.read_text())
        # Oldest first, but inside the pending bound (#2874): a stamp from
        # 1970 would end the held prompt as expired before the resumed
        # drain could type it, which is not what this case exercises.
        document["queued_at"] = time.time() - 60.0
        path.write_text(json.dumps(document) + "\n")
    report.require("primary/muse14/held-without-input", all(
        len(list((root / "registry/agents/foreign/queue/inbox").glob("*.json"))) == 1
        for root in (case.python_root, case.rust_root)), "a staged Muse editor took input")
    _change(case, {"status": "idle", "screen": ""})
    # The drain's recipient is the stand-in Muse this case launched. One that is gone is a
    # fixture failure, not a difference between the editions, and says so (#1002).
    gone = [edition for edition, root in (("Python", case.python_root), ("Rust", case.rust_root))
            if not _fixture_process_alive(_state(root).get("custom_pid"))]
    report.require("primary/muse14/fixture-alive-before-drain", not gone,
                   f"fixture error in primary/muse14: the stand-in Muse of the {' and '.join(gone)} "
                   "edition exited before the drain, so the drain compared nothing")
    if gone:
        _retire_fixture_processes(case, report)
        return
    _pair(harness, report, case, "primary/muse14/resumed-drain", ("drain", "foreign", *_COMMON))
    report.require("primary/muse14/delivered-once-in-order", all(
        _submitted(root) == ["held while staged"]
        for root in (case.python_root, case.rust_root)), "held Muse input was lost, repeated or reordered")
    _retire_fixture_processes(case, report)


def _muse_busy_followup(harness: Harness, report: Report) -> None:
    """#505 agentctl-muse-followup: an EXPECTED divergence, checked per edition.

    For a Muse that is running a turn, the Rust edition pastes an ordinary prompt into the empty
    editor and steers the turn with Enter, proved by the new user turn. By the owner's 2026-10-25
    decision this is not ported to Python, which keeps the prompt pending until the editor is
    idle and then delivers it. Neither edition may type it twice.
    """
    case = harness.case("primary-muse-busy-followup", {
        "harness": "muse", "custom_reported": True, "report_custom_session": True,
        "foreground_argv_mode": "missing",
    })
    for root in (case.python_root, case.rust_root):
        subprocess.run([
            str(root / "fake-herdr"), "pane", "run", _fixture_identity(root)[0],
            shlex.join([str(root / "fake-muse-runtime")]),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    adopted, _ = _pair(harness, report, case, "primary/muse-busy/adopt", (
        "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "muse", "--session", "session-1", *_COMMON,
    ))
    if adopted.returncode != 0:
        _retire_fixture_processes(case, report)
        return
    _change(case, {"status": "working", "custom_busy": True})
    prompt = "hold: stop after the current step"
    python, rust = harness.invoke(case, (
        "send", "foreign", prompt, "--message-id", "busy", "--ready-timeout", "0", *_COMMON,
    ))
    report.require("primary/muse-busy/python-waits-for-idle",
                   python.returncode == 75
                   and _submission_count(case.python_root, prompt) == 0
                   and (case.python_root / "registry/agents/foreign/queue/inbox/busy.json").is_file(),
                   f"Python typed into a busy Muse or lost the prompt: {python!r}")
    report.require("primary/muse-busy/rust-steers-once",
                   rust.returncode == 0
                   and _submission_count(case.rust_root, prompt) == 1
                   and _state(case.rust_root).get("paste_wrapped") is True
                   and (case.rust_root / "registry/agents/foreign/queue/processed/busy.json").is_file(),
                   f"Rust did not steer the busy Muse exactly once: {rust!r}")
    _change(case, {"status": "idle", "custom_busy": False, "custom_submitted": False,
                   "custom_draft": ""})
    harness.invoke(case, ("drain", "foreign", *_COMMON))
    report.require("primary/muse-busy/delivered-once-each",
                   all(_submission_count(root, prompt) == 1
                       and (root / "registry/agents/foreign/queue/processed/busy.json").is_file()
                       for root in (case.python_root, case.rust_root)),
                   "the idle drain lost or repeated the busy-time prompt")
    _retire_fixture_processes(case, report)


def _handoff_and_pending(harness: Harness, report: Report) -> None:
    case = harness.case("primary-handoff")
    if not _start(harness, report, case, "primary/handoff/start"):
        return
    _change(case, {"status": "working", "screen": "unrecognized terminal layout\n"})
    _pair(harness, report, case, "primary/handoff/busy-pending",
          ("send", "worker", "queued before handoff", "--message-id", "waiting", "--ready-timeout", "0", *_COMMON), 75)
    _pair(harness, report, case, "primary/handoff/pause", ("pause", "worker", *_COMMON))
    for command in (("send", "worker", "refuse while paused"), ("drain", "worker"), ("goal", "worker", "refuse new goal")):
        _pair(harness, report, case, f"primary/handoff/paused-{command[0]}", (*command, *_COMMON), 75)
    _pair(harness, report, case, "primary/handoff/attach", ("attach", "worker", *_COMMON))
    _pair(harness, report, case, "primary/handoff/read", ("read", "worker", *_COMMON))
    report.require("primary/handoff/preserved-input", all(_submitted(root) == []
                   and _state(root).get("focused") == _fixture_identity(root)[0] for root in (case.python_root, case.rust_root)),
                   "handoff injected input or failed to focus the owned pane")
    _change(case, {"status": "idle", "screen": ""})
    _pair(harness, report, case, "primary/handoff/resume", ("resume", "worker", *_COMMON))
    _pair(harness, report, case, "primary/handoff/drain", ("drain", "worker", *_COMMON))
    report.require("primary/handoff/pending-once", all(_submitted(root) == ["queued before handoff"]
                   for root in (case.python_root, case.rust_root)) and
                   _queue_snapshot(case.python_root, "registry/agents/worker/queue") == _queue_snapshot(case.rust_root, "registry/agents/worker/queue"),
                   "resume lost, duplicated, or changed the pending request")
    _change(case, {"run_mode": "fail"})
    # Transport lost after the write (#2874/#2875): the fixture submits the
    # prompt, so it stands newly above the composer beyond the pre-typing
    # baseline and the screen transcript-region proof proves it taken in
    # both editions. Delivered is the truthful definite state; the
    # recipient never changed here, so pane-level proof is admissible.
    _pair(harness, report, case, "primary/handoff/ambiguous",
          ("send", "worker", "uncertain request", "--message-id", "uncertain", *_COMMON))
    _change(case, {"run_mode": "normal"})
    _pair(harness, report, case, "primary/handoff/no-replay", ("drain", "worker", *_COMMON))
    report.require("primary/handoff/uncertain-retained", all(
        _submitted(root) == ["queued before handoff", "uncertain request"]
        and (root / "registry/agents/worker/queue/processed/uncertain.json").exists()
        and not (root / "registry/agents/worker/queue/failed/uncertain.json").exists()
        for root in (case.python_root, case.rust_root)), "uncertain work was replayed or discarded")


def _queue_lanes(harness: Harness, report: Report) -> None:
    """The Rust edition's expiring and cancellable prompts, and the other edition's refusal.

    A prompt sent with --ttl goes to inbox.v2/, which the Python edition must refuse to drain or
    add to rather than type without honouring the expiry; the Rust edition types it, and sets a
    cancelled one aside untyped. Both projects run the same edition at each step, so the paired
    outcomes must agree.
    """
    case = harness.case("primary-queue-lanes")
    if not _start(harness, report, case, "primary/lanes/start"):
        return
    rust, python = harness.rust, harness.python
    roots = (case.python_root, case.rust_root)

    def both(command: Sequence[str], label: str, arguments: Sequence[str], expected: int) -> tuple[Outcome, Outcome]:
        # The same edition in both projects, so the two outcomes must agree with each other.
        first = harness._invoke_one(command, case.python_root, arguments)
        second = harness._invoke_one(command, case.rust_root, arguments)
        report.require(label, first.returncode == second.returncode == expected,
                       f"expected rc {expected}; first={first!r} second={second!r}")
        return first, second

    _change(case, {"status": "working", "screen": "unrecognized terminal layout\n"})
    both(rust, "primary/lanes/send-ttl", ("send", "worker", "expiring prompt", "--ttl", "3600",
                                           "--message-id", "lane", "--ready-timeout", "0", *_COMMON), 75)
    both(rust, "primary/lanes/send-cancelled", ("send", "worker", "cancelled prompt", "--ttl", "3600",
                                                 "--message-id", "gone", "--ready-timeout", "0", *_COMMON), 75)
    report.require("primary/lanes/second-inbox", all(
        (root / "registry/agents/worker/queue/inbox.v2/lane.json").is_file()
        and not (root / "registry/agents/worker/queue/inbox/lane.json").exists() for root in roots),
        "a prompt with --ttl did not go to inbox.v2/")
    outcomes = both(rust, "primary/lanes/cancel", ("cancel", "worker", "gone", "--reason", "superseded", *_COMMON), 0)
    report.require("primary/lanes/cancel-set-aside", all(
        isinstance(record := _json(outcome), dict) and record.get("outcome") == "set_aside" for outcome in outcomes),
        f"cancel of a waiting prompt in an idle queue did not set it aside: {outcomes!r}")
    _change(case, {"status": "idle", "screen": ""})
    for label, arguments in (("drain", ("drain", "worker", *_COMMON)),
                             ("send", ("send", "worker", "python prompt", *_COMMON))):
        refused = both(python, f"primary/lanes/python-refuses-{label}", arguments, 75)
        report.require(f"primary/lanes/python-refusal-reason-{label}", all(
            "only the Rust edition of agentctl honours" in outcome.stderr for outcome in refused),
            f"the other edition did not name the Rust edition: {refused!r}")
    report.require("primary/lanes/python-typed-nothing", all(
        _submitted(root) == [] for root in roots),
        "the other edition typed into a queue with Rust-only lanes")
    both(rust, "primary/lanes/rust-drain", ("drain", "worker", *_COMMON), 0)
    report.require("primary/lanes/rust-typed-once", all(
        _submitted(root) == ["expiring prompt"]
        and (root / "registry/agents/worker/queue/processed/lane.json").is_file()
        and (root / "registry/agents/worker/queue/cancelled/gone.json").is_file() for root in roots),
        "the Rust drain did not type the expiring prompt once, or the cancelled one left cancelled/")

    # Queue4's two inboxes: one prompt standing in inbox/ and
    # inbox.v2/ at once, the shape a crash between lanes leaves. It
    # can't be a _pair, because Python refuses the second lane
    # outright and should; Rust merges the pending copies into the
    # canonical lane — inbox/ for an ordering item, inbox.v2/ for
    # anything else that needed it — and types the prompt once, where
    # it used to type one copy and then error on the other.
    now = time.time()
    two_lane_cases: tuple[tuple[str, dict[str, object], str | None], ...] = (
        ("ordinary", {}, "inbox.v2"),
        ("barrier", {"delivery_order": {"kind": "barrier", "sequence": 0}}, "inbox"),
        ("order-deadline", {"delivery_order": {"kind": "barrier", "sequence": 0}}, None))
    for label, order, canonical in two_lane_cases:
        case = harness.case(f"primary-queue-lanes-two-{label}")
        if not _start(harness, report, case, f"primary/lanes/two-{label}-start"):
            continue
        roots = (case.python_root, case.rust_root)

        def both_roots(command: Sequence[str], name: str, arguments: Sequence[str],
                       expected: int) -> tuple[Outcome, Outcome]:
            first = harness._invoke_one(command, case.python_root, arguments)
            second = harness._invoke_one(command, case.rust_root, arguments)
            report.require(name, first.returncode == second.returncode == expected,
                           f"expected rc {expected}; first={first!r} second={second!r}")
            return first, second

        def holding(root: Path) -> list[str]:
            queue = root / "registry/agents/worker/queue"
            return sorted(path.parent.name for path in queue.glob("*/teach-1.json"))

        for root in roots:
            for lane, attempts in (("inbox", 0), ("inbox.v2", 1)):
                directory = root / "registry/agents/worker/queue" / lane
                directory.mkdir(mode=0o700, parents=True, exist_ok=True)
                fields: dict[str, object] = (
                    {"not_after": 9999999999999}
                    if label == "order-deadline" and lane == "inbox.v2" else {})
                (directory / "teach-1.json").write_text(json.dumps({
                    "id": "teach-1", "text": "the teaching", "queued_at": now - 60,
                    "delivery_attempts": attempts, **order, **fields}), encoding="utf-8")
                os.chmod(directory / "teach-1.json", 0o600)
        refused = both_roots(python, f"primary/lanes/two-{label}-python-refuses",
                             ("drain", "worker", *_COMMON), 75)
        report.require(f"primary/lanes/two-{label}-python-untouched", all(
            "only the Rust edition of agentctl honours" in outcome.stderr
            for outcome in refused)
            and all(_submitted(root) == [] and holding(root) == ["inbox", "inbox.v2"]
                    for root in roots),
            f"Python typed or moved a two-inbox prompt: {refused!r}")
        if canonical is None:
            # Two lanes that merge into an ordering item carrying a
            # deadline refuse by name, with both copies where they were.
            drained = tuple(harness._invoke_one(rust, root, ("drain", "worker", *_COMMON))
                            for root in roots)
            report.require("primary/lanes/two-order-deadline-refused", all(
                outcome.returncode != 0
                and "merge into a delivery_order item carrying not_after" in outcome.stderr
                and "nothing was moved" in outcome.stderr for outcome in drained)
                and all(_submitted(root) == [] and holding(root) == ["inbox", "inbox.v2"]
                        for root in roots),
                f"Rust merged a deadline into an ordering item: {drained!r}")
            continue
        # A refusing pane shows the canonical lane the merge chose,
        # with the careful attempt count, before the prompt can type.
        _change(case, {"status": "working", "screen": "unrecognized terminal layout\n"})
        both_roots(rust, f"primary/lanes/two-{label}-canonical",
                   ("drain", "worker", "--ready-timeout", "0", *_COMMON), 75)
        report.require(f"primary/lanes/two-{label}-merged", all(
            holding(root) == [canonical]
            and json.loads((root / f"registry/agents/worker/queue/{canonical}/teach-1.json")
                           .read_text(encoding="utf-8")).get("delivery_attempts") == 1
            for root in roots),
            f"the two lanes didn't merge once into {canonical}")
        _change(case, {"status": "idle", "screen": ""})
        both_roots(rust, f"primary/lanes/two-{label}-drain",
                   ("drain", "worker", *_COMMON), 0)
        report.require(f"primary/lanes/two-{label}-typed-once", all(
            _submitted(root) == ["the teaching"] and holding(root) == ["processed"]
            for root in roots),
            "the merged prompt didn't type exactly once")


def _queue_supersede(harness: Harness, report: Report) -> None:
    """#1156 queue-supersede-key: only the newest pending copy per key is typed.

    Run once per edition (the same edition in both projects, as _queue_lanes):
    two sends under one key while the pane cannot take them, then a drain.
    The editions agree on the outcome and on the cancelled/ record; they
    differ only in lane placement - Rust writes keyed prompts to inbox.v2/,
    Python to the classic inbox it can also supersede within.
    """
    for edition, command, lane in (
        ("rust", harness.rust, "inbox.v2"),
        ("python", harness.python, "inbox"),
    ):
        case = harness.case(f"primary-queue-supersede-{edition}")
        if not _start(harness, report, case, f"primary/supersede-{edition}/start"):
            continue
        roots = (case.python_root, case.rust_root)

        def both(label: str, arguments: Sequence[str], expected: int) -> tuple[Outcome, Outcome]:
            first = harness._invoke_one(command, case.python_root, arguments)
            second = harness._invoke_one(command, case.rust_root, arguments)
            report.require(label, first.returncode == second.returncode == expected,
                           f"expected rc {expected}; first={first!r} second={second!r}")
            return first, second

        _change(case, {"status": "working", "screen": "unrecognized terminal layout\n"})
        both(f"primary/supersede-{edition}/send-first",
             ("send", "worker", "notice v1", "--supersede-key", "notice:worker",
              "--message-id", "sup-1", "--queue-only", *_COMMON), 0)
        outcomes = both(f"primary/supersede-{edition}/send-second",
                        ("send", "worker", "notice v2", "--supersede-key", "notice:worker",
                         "--message-id", "sup-2", "--queue-only", *_COMMON), 0)
        report.require(f"primary/supersede-{edition}/reported", all(
            isinstance(record := _json(outcome), dict)
            and record.get("superseded") == ["sup-1"] for outcome in outcomes),
            f"the replacing send did not name what it superseded: {outcomes!r}")

        def replaced_ok(root: Path) -> bool:
            path = root / "registry/agents/worker/queue/cancelled/sup-1.json"
            if not path.is_file():
                return False
            document = cast(dict[str, object], json.loads(path.read_text(encoding="utf-8")))
            return bool(document.get("cancel_reason") == "superseded"
                        and document.get("superseded_by") == "sup-2"
                        and document.get("supersede_key") == "notice:worker")

        report.require(f"primary/supersede-{edition}/set-aside", all(
            replaced_ok(root)
            and (root / f"registry/agents/worker/queue/{lane}/sup-2.json").is_file()
            and not (root / f"registry/agents/worker/queue/{lane}/sup-1.json").exists()
            for root in roots),
            "the older copy was not set aside as superseded, or the newest is not pending")
        _change(case, {"status": "idle", "screen": ""})
        both(f"primary/supersede-{edition}/drain", ("drain", "worker", *_COMMON), 0)
        report.require(f"primary/supersede-{edition}/typed-newest-only", all(
            _submitted(root) == ["notice v2"] for root in roots),
            "the drain did not type only the newest copy")


def _registry_and_interop(harness: Harness, report: Report) -> None:
    defaults = harness.case("primary-default-registry")
    _pair(harness, report, defaults, "primary/default-registry/start", ("start", "worker", "--herdr-bin", "<HERDR>"))
    report.require("primary/default-registry/location", all((root / ".agentctl/agents/worker/agent.json").is_file()
                   for root in (defaults.python_root, defaults.rust_root)), "default registry was not .agentctl")
    older = harness.case("primary-record-defaults")
    if _start(harness, report, older, "primary/old-record/start"):
        for root in (older.python_root, older.rust_root):
            path = root / "registry/agents/worker/agent.json"
            record = json.loads(path.read_text(encoding="utf-8"))
            for key in ("adapter", "mode", "backend", "paused", "runtime_home"):
                record.pop(key, None)
            path.write_text(json.dumps(record), encoding="utf-8")
        python, _ = _pair(harness, report, older, "primary/old-record/defaults", ("status", "worker", *_COMMON))
        record = _json(python)
        report.require("primary/old-record/compatible", isinstance(record, dict) and all(record.get(key) == value
                       for key, value in {"adapter": "herdr", "mode": "interactive", "backend": "herdr",
                                          "paused": False, "runtime_home": None}.items()),
                       f"older records lost their interactive defaults: {record!r}")
    for option in ("--registry", "--state"):
        for before in (True, False):
            label = f"primary/global/{option}/{'before' if before else 'after'}"
            case = harness.case(label)
            shared = (option, "<ROOT>/chosen", "--herdr-bin", "<HERDR>")
            def command(*args: str) -> tuple[str, ...]:
                return (*shared, *args) if before else (*args, *shared)
            _pair(harness, report, case, label + "/start", command("start", "worker"))
            _pair(harness, report, case, label + "/status", command("status", "worker"))
            report.require(label + "/default-record", all(
                (root / "chosen/agents/worker/agent.json").is_file() and not (root / ".agentctl").exists()
                and _state(root).get("launch_arguments") == [
                    "--no-alt-screen", "--config", "model_reasoning_effort=medium", "--yolo"]
                for root in (case.python_root, case.rust_root)), "registry alias/placement or native defaults changed")
    for label, producer, consumer in (("python-rust", harness.python, harness.rust), ("rust-python", harness.rust, harness.python)):
        case = harness.case(f"primary/interop/{label}")
        root = case.python_root
        started = harness._invoke_one(producer, root, _with_effort(("start", "worker", *_COMMON)))
        path = root / "registry/agents/worker/agent.json"
        if path.exists():
            record = json.loads(path.read_text(encoding="utf-8"))
            record["extension_metadata"] = {"purpose": "review", "labels": ["persistent"]}
            path.write_text(json.dumps(record), encoding="utf-8")
        paused = harness._invoke_one(consumer, root, ("pause", "worker", *_COMMON))
        refused = harness._invoke_one(producer, root, ("send", "worker", "human owns input", *_COMMON))
        resumed = harness._invoke_one(consumer, root, ("resume", "worker", *_COMMON))
        _wait_for_queue_quiescence(case, report, f"primary/interop/{label}/quiescence")
        sent = harness._invoke_one(consumer, root, ("send", "worker", "shared primary registry", *_COMMON))
        stopped = harness._invoke_one(producer, root, ("stop", "worker", *_COMMON))
        outcomes = (started, paused, resumed, sent, stopped)
        report.require(f"primary/interop/{label}", all(outcome.returncode == 0 for outcome in outcomes)
                       and refused.returncode == 75 and _submitted(root) == ["shared primary registry"],
                       f"canonical registry/handoff incompatible: {outcomes!r}; refused={refused!r}")
        archives = list((root / "registry/archive").glob("*/agent.json"))
        report.require(f"primary/interop/{label}/extension-metadata", len(archives) == 1
                       and json.loads(archives[0].read_text(encoding="utf-8")).get("extension_metadata")
                       == {"purpose": "review", "labels": ["persistent"]},
                       "another edition discarded unknown record metadata during handoff/retirement")


def _legacy_adopted_registry_and_queue(harness: Harness, report: Report) -> None:
    """Read and drain one literal pre-profile adopted record and queue artifact.

    The record sits in registry layout 1 (``registry/foreign``), as every build before #593
    registry-agents-subdir wrote it. ``status`` reads it in place; ``drain`` writes, so both
    editions first move it to layout 2 (``registry/agents/foreign``), identically.
    """

    case = harness.case("primary-legacy-adopted-registry")
    # The field set is derived from AgentRecord in pre-profile revision
    # 475c2498c2c54767f70e3056cf6fda668738205a. These are constructed test
    # artifacts rather than captured command output; each root has distinct
    # expected_cwd bytes, which are frozen before either edition reads them.
    for root in (case.python_root, case.rust_root):
        agent_root = root / "registry/foreign"
        queue = agent_root / "queue"
        for directory in (
            root / "registry", agent_root, queue,
            queue / "inbox", queue / "inflight", queue / "processed", queue / "failed",
        ):
            directory.mkdir(mode=0o700, exist_ok=True)
            directory.chmod(0o700)
        record = {
            "name": "foreign",
            "token": "legacy-token",
            "harness": "codex",
            "cwd": str(root),
            "created_at": 1.0,
            "schema": 1,
            "lifecycle": "running",
            "workspace_id": "w1",
            "tab_id": _fixture_identity(root)[0].replace(":p", ":t", 1),
            "pane_id": _fixture_identity(root)[0],
            "session_agent": "codex",
            "session_value": "session-1",
            "model": None,
            "resume": None,
            "arguments": [],
            "error": None,
            "goal": None,
            "goal_delivery": None,
            "goal_session_id": None,
            "goal_command": None,
            "goal_messages": {},
            "goal_message_id": None,
            "adapter": "herdr-foreign",
            "mode": "interactive",
            "backend": "herdr",
            "paused": False,
            "runtime_home": None,
        }
        binding = {
            "kind": "session",
            "agent": "codex",
            "value": "session-1",
            "expected_agent": "codex",
            "expected_workspace": None,
            "expected_cwd": str(root),
        }
        artifacts = {
            agent_root / "agent.json": json.dumps(record, sort_keys=True) + "\n",
            queue / "target.json": json.dumps(binding, sort_keys=True) + "\n",
            queue / "inbox/000000000007.json": (
                '{"seq":7,"text":"legacy fifo","tui_delivery_attempts":0}\n'
            ),
        }
        for path, content in artifacts.items():
            path.write_text(content, encoding="utf-8")
            path.chmod(0o600)

    immutable_paths = ("agent.json", "queue/target.json")
    immutable_before = [
        {
            relative: (root / "registry/foreign" / relative).read_bytes()
            for relative in immutable_paths
        }
        for root in (case.python_root, case.rust_root)
    ]
    queue_before_status = [
        _queue_snapshot(root, "registry/foreign/queue")
        for root in (case.python_root, case.rust_root)
    ]

    python, _ = _pair(
        harness, report, case, "primary/legacy-adopted/status",
        ("status", "foreign", *_COMMON),
    )
    status = _json(python)
    report.require(
        "primary/legacy-adopted/status-shape",
        isinstance(status, dict)
        and status.get("adapter") == "herdr-foreign"
        and status.get("agent_status") == "idle"
        and status.get("pending") == ["000000000007"],
        f"pre-profile adopted record or pending queue was not readable: {status!r}",
    )
    immutable_after_status = [
        {
            relative: (root / "registry/foreign" / relative).read_bytes()
            for relative in immutable_paths
        }
        for root in (case.python_root, case.rust_root)
    ]
    queue_after_status = [
        _queue_snapshot(root, "registry/foreign/queue")
        for root in (case.python_root, case.rust_root)
    ]
    report.require(
        "primary/legacy-adopted/status-nonmutation",
        immutable_after_status == immutable_before
        and queue_after_status == queue_before_status,
        "status rewrote the pre-profile record, binding, or queue",
    )
    drained = harness.invoke(case, ("drain", "foreign", *_COMMON))
    # The migration notice names each edition's own registry path.
    notices = [
        outcome.stderr.replace(str(root), "<ROOT>")
        for outcome, root in zip(drained, (case.python_root, case.rust_root), strict=True)
    ]
    report.require(
        "primary/legacy-adopted/drain",
        drained[0].returncode == drained[1].returncode == 0
        and _json_agree(drained[0], drained[1], harness.same_edition)
        and notices[0] == notices[1],
        f"editions disagree on draining a layout-1 agent: {drained!r}",
    )
    tripwires = [root / "registry/agents/agent.json" for root in (case.python_root, case.rust_root)]
    report.require(
        "primary/legacy-adopted/layout-migrated",
        all(
            not (root / "registry/foreign").exists()
            and (root / "registry/agents/foreign/agent.json").is_file()
            and not (root / "registry/.foreign.lock").exists()
            and not (root / "registry/.foreign.rank.lock").exists()
            for root in (case.python_root, case.rust_root)
        )
        and all(path.is_file() for path in tripwires)
        and tripwires[0].read_bytes() == tripwires[1].read_bytes()
        and isinstance(json.loads(tripwires[0].read_text(encoding="utf-8")), str)
        and all("registry layout 2" in outcome.stderr for outcome in drained),
        "a write did not move the layout-1 agent, or the editions moved it differently: "
        f"{drained!r}",
    )
    snapshots = [
        _queue_snapshot(root, "registry/agents/foreign/queue")
        for root in (case.python_root, case.rust_root)
    ]
    immutable_after_drain = [
        {
            relative: (root / "registry/agents/foreign" / relative).read_bytes()
            for relative in immutable_paths
        }
        for root in (case.python_root, case.rust_root)
    ]
    processed = snapshots[0].get("processed/000000000007.json")
    report.require(
        "primary/legacy-adopted/drained-once",
        # Queued before the sender header existed, so drained exactly as written.
        all(_state(root).get("submitted") == ["legacy fifo"]
            and not list((root / "registry/agents/foreign/queue/inbox").iterdir())
            and (root / "registry/agents/foreign/queue/processed/000000000007.json").is_file()
            for root in (case.python_root, case.rust_root))
        and immutable_after_drain == immutable_before
        and snapshots[0] == snapshots[1]
        and set(snapshots[0]) == {"processed/000000000007.json"}
        and isinstance(processed, dict)
        and processed.get("seq") == 7
        and processed.get("text") == "legacy fifo"
        and processed.get("tui_delivery_attempts") == 0,
        f"pre-profile pending artifact diverged or was lost: {snapshots!r}",
    )
    _change(case, {"empty_shell": True})
    _pair(
        harness,
        report,
        case,
        "primary/legacy-adopted/dead-stop-refusal",
        ("stop", "foreign", *_COMMON),
        75,
    )
    report.require(
        "primary/legacy-adopted/dead-stop-preserved",
        all(
            (root / "registry/agents/foreign/agent.json").is_file()
            and not _state(root).get("closed")
            and not _state(root).get("closed_panes")
            for root in (case.python_root, case.rust_root)
        ),
        "legacy adopted record without shell identity was retired or mutated",
    )

    _change(case, {"fail_read": True})
    capture_failures = []
    for command, root in (
        (harness.python, case.python_root), (harness.rust, case.rust_root),
    ):
        record_path = root / "registry/agents/foreign/agent.json"
        digest = hashlib.sha256(record_path.read_bytes()).hexdigest()
        capture_failures.append(harness._invoke_one(command, root, (
            "stop", "foreign", "--recover-legacy-adoption",
            "--expected-token", "legacy-token",
            "--expected-record-sha256", digest,
            *_COMMON,
        )))
    report.require(
        "primary/legacy-adopted/capture-failure-is-busy",
        all(outcome.returncode == 75 for outcome in capture_failures)
        and all((root / "registry/agents/foreign/agent.json").is_file()
                for root in (case.python_root, case.rust_root)),
        f"legacy recovery capture failures did not preserve delivery classification: {capture_failures!r}",
    )
    _change(case, {"fail_read": False})

    outcomes: list[Outcome] = []
    recovery_values: list[dict[str, object]] = []
    for command, root in (
        (harness.python, case.python_root), (harness.rust, case.rust_root),
    ):
        record_path = root / "registry/agents/foreign/agent.json"
        digest = hashlib.sha256(record_path.read_bytes()).hexdigest()
        outcome = harness._invoke_one(command, root, (
            "stop", "foreign", "--recover-legacy-adoption",
            "--expected-token", "legacy-token",
            "--expected-record-sha256", digest,
            *_COMMON,
        ))
        outcomes.append(outcome)
        value = json.loads(outcome.stdout) if outcome.returncode == 0 else {}
        if isinstance(value, dict):
            report.require(
                f"primary/legacy-adopted/recovery-hash-{root.parent.name}",
                value.get("record_sha256") == digest,
                f"recovery did not report its exact record digest: {outcome!r}",
            )
            value["record_sha256"] = "<ROOT-SPECIFIC-HASH>"
        recovery_values.append(value)
    report.require(
        "primary/legacy-adopted/recovery-parity",
        all(outcome.returncode == 0 and not outcome.stderr for outcome in outcomes)
        and _paired_agree(recovery_values[0], recovery_values[1], harness.same_edition),
        f"legacy recovery diverged: {outcomes!r}",
    )
    report.require(
        "primary/legacy-adopted/recovery-preserves-bytes-and-runtime",
        all(
            not (root / "registry/agents/foreign").exists()
            and not _state(root).get("closed")
            and not _state(root).get("closed_panes")
            and len(list((root / "registry/archive").glob("*/agent.json"))) == 1
            and list((root / "registry/archive").glob("*/agent.json"))[0].read_bytes()
                == immutable_after_drain[index]["agent.json"]
            and _queue_snapshot(
                list((root / "registry/archive").glob("*"))[0], "queue"
            ) == snapshots[index]
            for index, root in enumerate((case.python_root, case.rust_root))
        ),
        "explicit recovery changed legacy record/queue bytes or mutated its runtime",
    )


def _ownership(harness: Harness, report: Report) -> None:
    for label, change in (("unavailable", {"offline": True}), ("replacement", {"name": "different"}),
                          ("late-human-pane", {"extra_pane_on_read": True})):
        case = harness.case(f"primary/ownership/{label}")
        if not _start(harness, report, case, f"primary/ownership/{label}/start"):
            continue
        _change(case, change)
        if label == "late-human-pane":
            python, _ = _pair(harness, report, case, "primary/ownership/late-pane-stop", ("stop", "worker", *_COMMON))
            result = _json(python)
            report.require("primary/ownership/human-pane-preserved", isinstance(result, dict)
                           and result.get("pane_closed") is True and result.get("tab_closed") is False
                           and all(_state(root).get("closed_panes") == [_fixture_identity(root)[0]] and _state(root).get("extra_pane")
                                   for root in (case.python_root, case.rust_root)),
                           f"closing the owned pane also closed the human pane: {result!r}")
        else:
            _pair(harness, report, case, f"primary/ownership/{label}/status", ("status", "worker", *_COMMON))
            outcomes = harness.invoke(case, ("stop", "worker", *_COMMON))
            report.require(f"primary/ownership/{label}/stop-refusal", all(outcome.returncode == 69 for outcome in outcomes)
                           and all((root / "registry/agents/worker/agent.json").exists() and not _state(root).get("closed")
                           for root in (case.python_root, case.rust_root)), f"uncertain identity was retired: {outcomes!r}")


def _adopted_generation(harness: Harness, report: Report, label: str) -> PairCase | None:
    """Produce foreign records through the CLI with real foreground generations."""
    case = harness.case(label, {"empty_shell": True, "sessionless": True})
    for root in (case.python_root, case.rust_root):
        subprocess.run([
            str(root / "fake-herdr"), "agent", "start", "external-runtime",
            "--kind", "codex", "--pane", "w1:p1", "--timeout", "1", "--",
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    outcomes = _pair(harness, report, case, label + "/adopt", (
        "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "codex", *_COMMON,
    ))
    if any(outcome.returncode != 0 for outcome in outcomes):
        _retire_fixture_processes(case, report)
        return None
    return case


def _record_document(path: Path) -> dict[str, object]:
    value: object = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise TypeError("fixture record must be an object")
    return {str(key): item for key, item in value.items()}


def _artifact_bytes(directory: Path) -> dict[str, bytes]:
    """Capture original artifacts, including arbitrary forensic file formats."""
    return {path.relative_to(directory).as_posix(): path.read_bytes()
            for path in directory.rglob("*") if path.is_file()}


def _dead_adopted_retirement(harness: Harness, report: Report) -> None:
    """Cross-consume raw adopted records without consulting the restarted server."""
    case = _adopted_generation(harness, report, "primary/dead-adopted")
    if case is None:
        return
    originals: list[dict[str, bytes]] = []
    tokens: list[str] = []
    digests: list[str] = []
    for root in (case.python_root, case.rust_root):
        directory = root / "registry/agents/foreign"
        path = directory / "agent.json"
        document = _record_document(path)
        token = document["token"]
        if not isinstance(token, str):
            raise TypeError("fixture record token must be a string")
        tokens.append(token)
        document["future_metadata"] = {"preserve": "☃", "opaque": [1, None, True]}
        path.write_bytes((json.dumps(document, ensure_ascii=False, indent=1) + "\n \n").encode())
        artifacts = {
            "output.json": b'{"text":"saved output","captured_at":7}\n',
            "operator-note.bin": b"\x00\xffpreserve\r\n",
            "queue/.delivery.lock": b"",
            "queue/inbox/pending.json": b'{"id":"pending","text":"never replay","queued_at":1}\n',
            "queue/inflight/uncertain.json": b'{"id":"uncertain","text":"maybe submitted"}\n',
            "queue/failed/quarantined.json": b'{"id":"quarantined","text":"do not retry"}\n',
            "queue/failed/quarantined.json.error": b'{"outcome":"possibly_submitted"}\n',
            "queue/processed/done.json": b'{"id":"done","text":"already submitted"}\n',
        }
        for relative, content in artifacts.items():
            target = directory / relative
            target.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            target.write_bytes(content)
            target.chmod(0o600)
        originals.append(_artifact_bytes(directory))
        digests.append(hashlib.sha256(path.read_bytes()).hexdigest())
    _retire_fixture_processes(case, report)
    _change(case, {
        "closed": False, "closed_panes": [], "empty_shell": True,
        "fixture_shell_pid": harness.replacement_shell.pid,
        "fixture_shell_executable": harness.fixture_shell_executable,
    })
    # Each consumer reads the other edition's producer record in its own fixture root.
    consumers = ((harness.rust, case.python_root), (harness.python, case.rust_root))
    refused = [harness._invoke_one(command, root, ("stop", "foreign", *_COMMON))
               for command, root in consumers]
    actions = [_stop_recovery_arguments(outcome) for outcome in refused]
    report.require("primary/dead-adopted/restart-advice", all(
        outcome.returncode == 75 and "recorded pane shell generation changed" in outcome.stderr
        and arguments is not None and "--retire-dead-adoption" in arguments
        and "--recover-legacy-adoption" not in arguments
        and _option_values(arguments, "--expected-token") == [_printed_token(token)]
        and _option_values(arguments, "--expected-record-sha256") == [digest]
        for outcome, arguments, token, digest in zip(refused, actions, tokens, digests, strict=True)
    ), f"restart refused without exact dead-adoption advice: {refused!r}")
    _change(case, {"offline": True})
    offline_refused = [harness._invoke_one(command, root, ("stop", "foreign", *_COMMON))
                       for command, root in consumers]
    report.require("primary/dead-adopted/offline-advice", all(
        outcome.returncode == 69 and (arguments := _stop_recovery_arguments(outcome)) is not None
        and "--retire-dead-adoption" in arguments
        and _option_values(arguments, "--expected-token") == [_printed_token(token)]
        and _option_values(arguments, "--expected-record-sha256") == [digest]
        for outcome, token, digest in zip(offline_refused, tokens, digests, strict=True)
    ), f"offline failure lost previously captured authority: {offline_refused!r}")
    calls = [_fixture_calls(root) for _command, root in consumers]
    for label, extra in (
        ("missing-assertions", ()),
        ("missing-digest", ("--expected-token", "stale-token")),
        ("both-selectors", ("--recover-legacy-adoption",)),
    ):
        outcomes = [harness._invoke_one(command, root, (
            "stop", "foreign", "--retire-dead-adoption", *extra, *_COMMON,
        )) for command, root in consumers]
        report.require("primary/dead-adopted/cli/" + label, all(
            outcome.returncode == 2
            and (arguments := _stop_recovery_arguments(outcome)) is not None
            and arguments[-1] == "doctor" for outcome in outcomes
        ), f"invalid retirement syntax did not refuse with advice: {outcomes!r}")
    for label, change in (("token", "token"), ("same-token-raw-bytes", "format")):
        for index, (_command, root) in enumerate(consumers):
            path = root / "registry/agents/foreign/agent.json"
            content = originals[index]["agent.json"]
            if change == "token":
                document = _record_document(path)
                document["token"] = "replacement-token"
                path.write_text(json.dumps(document), encoding="utf-8")
            else:
                path.write_bytes(content + b"\n")
        outcomes = [
            harness._invoke_one(command, root, arguments[1:]) if arguments is not None
            else Outcome(1, "", "missing captured command")
            for (command, root), arguments in zip(consumers, actions, strict=True)
        ]
        report.require("primary/dead-adopted/stale-advice/" + label, all(
            outcome.returncode == 75
            and (arguments := _stop_recovery_arguments(outcome)) is not None
            and arguments[-1] == "doctor" for outcome in outcomes
        ) and all((root / "registry/agents/foreign/agent.json").is_file()
                  and _fixture_calls(root) == calls[index]
                  for index, (_command, root) in enumerate(consumers)),
                       f"stale command acquired new record authority: {outcomes!r}")
        for index, (_command, root) in enumerate(consumers):
            (root / "registry/agents/foreign/agent.json").write_bytes(originals[index]["agent.json"])
    retired = [
        harness._invoke_one(command, root, arguments[1:]) if arguments is not None
        else Outcome(1, "", "missing captured command")
        for (command, root), arguments in zip(consumers, actions, strict=True)
    ]
    values: list[object] = []
    for index, ((_command, root), outcome) in enumerate(zip(consumers, retired, strict=True)):
        value = _json(outcome)
        report.require(f"primary/dead-adopted/interop/{index}", outcome.returncode == 0
                       and not outcome.stderr and isinstance(value, dict)
                       and value.get("record_sha256") == digests[index]
                       and value.get("retired_dead_adoption") is True
                       and value.get("runtime_preserved") is True
                       and value.get("pane_closed") is False and value.get("tab_closed") is False,
                       f"dead adoption did not retire through the other edition: {outcome!r}")
        if isinstance(value, dict):
            value["record_sha256"] = "<RAW-RECORD-HASH>"
        values.append(value)
    report.require("primary/dead-adopted/result-parity",
                   _paired_agree(values[0], values[1], harness.same_edition),
                   f"retirement result schema differs: {values!r}")
    report.require("primary/dead-adopted/whole-original-preserved", all(
        not (root / "registry/agents/foreign").exists()
        and len(archived := list((root / "registry/archive").glob("*/agent.json"))) == 1
        # #2028 v2: the pending prompt is set aside raised in the
        # archived queue (cancelled, stranded-archived), never
        # preserved pending and never replayed; both editions agree.
        and (archived[0].parent / "queue/cancelled/pending.json").exists()
        and (archived[0].parent / "queue/cancelled/uncertain.json").exists()
        and not (archived[0].parent / "queue/inbox/pending.json").exists()
        and not (archived[0].parent / "queue/inflight/uncertain.json").exists()
        and all((archived[0].parent / relative).read_bytes() == content
                for relative, content in originals[index].items()
                if relative not in ("queue/inbox/pending.json", "queue/inflight/uncertain.json"))
        and _fixture_calls(root) == calls[index]
        and _submitted(root) == []
        and _state(root).get("closed_panes") == []
        for index, (_command, root) in enumerate(consumers)
    ) and harness.replacement_shell.poll() is None,
                   "retirement changed original bytes, replayed a prompt or touched the replacement shell")

    for label in ("live", "unknown-image", "missing-pin", "old-anchor", "nonrunning", "owned"):
        guarded = _adopted_generation(harness, report, "primary/dead-adopted/refuse-" + label)
        if guarded is None:
            continue
        assertions: list[tuple[str, str]] = []
        for root in (guarded.python_root, guarded.rust_root):
            path = root / "registry/agents/foreign/agent.json"
            document = _record_document(path)
            if label == "unknown-image":
                identity = document.get("harness_identity")
                if not isinstance(identity, dict) or not isinstance(identity.get("executable_inode"), int):
                    raise TypeError("fixture harness identity is missing")
                identity["executable_inode"] += 1
            elif label == "missing-pin":
                document["harness_identity"] = None
            elif label == "old-anchor":
                document["anchor_rule"] = 1
            elif label == "nonrunning":
                document["lifecycle"] = "stopped"
            elif label == "owned":
                document["adapter"] = "herdr"
            path.write_text(json.dumps(document), encoding="utf-8")
            token = document["token"]
            if not isinstance(token, str):
                raise TypeError("fixture record token must be a string")
            assertions.append((token, hashlib.sha256(path.read_bytes()).hexdigest()))
        _change(guarded, {"offline": True})
        before = [_fixture_calls(root) for root in (guarded.python_root, guarded.rust_root)]
        outcomes = [harness._invoke_one(command, root, (
            "stop", "foreign", "--retire-dead-adoption", "--expected-token", token,
            "--expected-record-sha256", digest, *_COMMON,
        )) for command, root, (token, digest) in zip(
            (harness.python, harness.rust), (guarded.python_root, guarded.rust_root), assertions, strict=True,
        )]
        report.require("primary/dead-adopted/guard/" + label, all(
            outcome.returncode == 75
            and (arguments := _stop_recovery_arguments(outcome)) is not None
            and arguments[-1] == "doctor" for outcome in outcomes
        ) and all((root / "registry/agents/foreign/agent.json").is_file()
                  and _fixture_calls(root) == before[index]
                  for index, root in enumerate((guarded.python_root, guarded.rust_root))),
                       f"{label} record was retired or queried Herdr: {outcomes!r}")
        _change(guarded, {"offline": False})
        _retire_fixture_processes(guarded, report)


def _managed_dead_recovery(harness: Harness, report: Report) -> None:
    case = harness.case("primary-managed-dead", {"empty_shell": False})
    if not _start(harness, report, case, "primary/managed-dead/start"):
        return
    _change(case, {"empty_shell": True, "sessionless": True})
    refused = harness.invoke(case, ("stop", "worker", *_COMMON))
    report.require(
        "primary/managed-dead/token-required",
        all(outcome.returncode == 75 for outcome in refused)
        and all((root / "registry/agents/worker/agent.json").is_file()
                and not _state(root).get("closed_panes")
                for root in (case.python_root, case.rust_root)),
        f"managed-dead retirement did not require a token: {refused!r}",
    )
    tokens = [
        json.loads((root / "registry/agents/worker/agent.json").read_text(encoding="utf-8"))["token"]
        for root in (case.python_root, case.rust_root)
    ]
    recovery_arguments = [_stop_recovery_arguments(outcome) for outcome in refused]
    report.require(
        "primary/managed-dead/exact-recovery-command",
        all(arguments is not None and "stop" in arguments and "worker" in arguments
            for arguments in recovery_arguments)
        and all(
            _option_values(arguments or (), "--registry") == ["<ROOT>/registry"]
            and _option_values(arguments or (), "--herdr-bin") == ["<ROOT>/fake-herdr"]
            and _option_values(arguments or (), "--expected-token") == [_printed_token(token)]
            for arguments, token in zip(recovery_arguments, tokens, strict=True)
        ),
        f"recovery command lost its trusted token or selected globals: {refused!r}",
    )
    original_records: list[tuple[Path, bytes]] = []
    for root in (case.python_root, case.rust_root):
        path = root / "registry/agents/worker/agent.json"
        original = path.read_bytes()
        original_records.append((path, original))
        document = json.loads(original)
        document["token"] += "-replacement"
        path.write_text(json.dumps(document), encoding="utf-8")
    stale_retries = [
        harness._invoke_one(command, root, arguments[1:])
        if arguments is not None else Outcome(1, "", "missing recovery command")
        for command, root, arguments in zip(
            (harness.python, harness.rust),
            (case.python_root, case.rust_root), recovery_arguments, strict=True,
        )
    ]
    report.require(
        "primary/managed-dead/stale-advice-preserves-replacement",
        all(outcome.returncode == 75 for outcome in stale_retries)
        and all(
            (arguments := _stop_recovery_arguments(outcome)) is not None
            and arguments[-1] == "doctor"
            and not _option_values(arguments, "--expected-token")
            for outcome in stale_retries
        )
        and all((root / "registry/agents/worker/agent.json").is_file()
                and not _state(root).get("closed_panes")
                for root in (case.python_root, case.rust_root)),
        f"stale advice acquired a replacement generation: {stale_retries!r}",
    )
    for path, original in original_records:
        path.write_bytes(original)
    _change(case, {"fail_read": True})
    capture_failures = [
        harness._invoke_one(command, root, (
            "stop", "worker", "--expected-token", token, *_COMMON,
        ))
        for command, root, token in zip(
            (harness.python, harness.rust),
            (case.python_root, case.rust_root),
            tokens,
            strict=True,
        )
    ]
    report.require(
        "primary/managed-dead/capture-failure-is-busy",
        all(outcome.returncode == 75 for outcome in capture_failures)
        and all((root / "registry/agents/worker/agent.json").is_file()
                for root in (case.python_root, case.rust_root)),
        f"managed-dead capture failures did not preserve delivery classification: {capture_failures!r}",
    )
    _change(case, {"fail_read": False, "fixture_shell_pid": 2_147_483_000})
    proof_failures = [
        harness._invoke_one(command, root, (
            "stop", "worker", "--expected-token", token, *_COMMON,
        ))
        for command, root, token in zip(
            (harness.python, harness.rust),
            (case.python_root, case.rust_root),
            tokens,
            strict=True,
        )
    ]
    report.require(
        "primary/managed-dead/procfs-failure-is-busy",
        all(outcome.returncode == 75 for outcome in proof_failures)
        and all((root / "registry/agents/worker/agent.json").is_file()
                for root in (case.python_root, case.rust_root)),
        f"managed-dead procfs failures diverged: {proof_failures!r}",
    )
    _change(case, {
        "fixture_shell_pid": harness.fixture_shell.pid,
        "fail_process_info": True,
    })
    control_failures = [
        harness._invoke_one(command, root, (
            "stop", "worker", "--expected-token", token, *_COMMON,
        ))
        for command, root, token in zip(
            (harness.python, harness.rust),
            (case.python_root, case.rust_root),
            tokens,
            strict=True,
        )
    ]
    report.require(
        "primary/managed-dead/process-info-failure-is-busy",
        all(outcome.returncode == 75 for outcome in control_failures)
        and all((root / "registry/agents/worker/agent.json").is_file()
                for root in (case.python_root, case.rust_root)),
        f"managed-dead process-info failures diverged: {control_failures!r}",
    )
    _change(case, {"fail_process_info": False})
    for field, value in (("mode", "headless"), ("backend", "tmux")):
        original_documents: list[tuple[Path, dict[str, object]]] = []
        for root in (case.python_root, case.rust_root):
            path = root / "registry/agents/worker/agent.json"
            document = json.loads(path.read_text(encoding="utf-8"))
            original_documents.append((path, document.copy()))
            document[field] = value
            path.write_text(json.dumps(document), encoding="utf-8")
        malformed = [
            harness._invoke_one(command, root, (
                "stop", "worker", "--expected-token", token, *_COMMON,
            ))
            for command, root, token in zip(
                (harness.python, harness.rust),
                (case.python_root, case.rust_root),
                tokens,
                strict=True,
            )
        ]
        report.require(
            f"primary/managed-dead/malformed-{field}-refusal",
            all(outcome.returncode == 75 for outcome in malformed)
            and all(not _state(root).get("closed_panes")
                    for root in (case.python_root, case.rust_root)),
            f"malformed managed record was not refused consistently: {malformed!r}",
        )
        for path, document in original_documents:
            path.write_text(json.dumps(document), encoding="utf-8")
    # #3050 stopping-recovery: a half-stopped record takes the same
    # exact shell proof as a running one. Unproved it refuses; proved,
    # the recovery below archives it (a running record's recovery is
    # the quoted-globals case).
    for root in (case.python_root, case.rust_root):
        path = root / "registry/agents/worker/agent.json"
        document = json.loads(path.read_text(encoding="utf-8"))
        document["lifecycle"] = "stopping"
        path.write_text(json.dumps(document), encoding="utf-8")
    _change(case, {"fail_process_info": True})
    stopping = [
        harness._invoke_one(command, root, (
            "stop", "worker", "--expected-token", token, *_COMMON,
        ))
        for command, root, token in zip(
            (harness.python, harness.rust),
            (case.python_root, case.rust_root),
            tokens,
            strict=True,
        )
    ]
    report.require(
        "primary/managed-dead/stopping-without-proof-refusal",
        all(outcome.returncode == 75 for outcome in stopping)
        and all(not _state(root).get("closed_panes")
                for root in (case.python_root, case.rust_root)),
        f"unproved stopping generation was retired: {stopping!r}",
    )
    _change(case, {"fail_process_info": False})
    outcomes = []
    for command, root, arguments in zip(
        (harness.python, harness.rust), (case.python_root, case.rust_root),
        recovery_arguments, strict=True,
    ):
        outcomes.append(harness._invoke_one(command, root, arguments[1:])
                        if arguments is not None else Outcome(1, "", "missing recovery command"))
    report.require(
        "primary/managed-dead/recovery-parity",
        all(outcome.returncode == 0 for outcome in outcomes)
        and _json_agree(outcomes[0], outcomes[1], harness.same_edition)
        and all(
            _state(root).get("closed_panes") == [_fixture_identity(root)[0]]
            and not (root / "registry/agents/worker").exists()
            and len(list((root / "registry/archive").glob("*/output.json"))) == 1
            and [json.loads(path.read_text(encoding="utf-8"))["lifecycle"]
                 for path in (root / "registry/archive").glob("*/agent.json")] == ["stopped"]
            for root in (case.python_root, case.rust_root)
        ),
        f"managed-dead retirement diverged: {outcomes!r}",
    )


def _stop_recovery_quoted_globals(harness: Harness, report: Report) -> None:
    """Execute refusal advice with literal spaces, quotes, and shell characters."""
    case = harness.case("primary-stop-quoted-globals")
    registry = "private state's $(literal); registry"
    executable = "fake herdr's $(literal); executable"
    common = (f"--registry=<ROOT>/{registry}", f"--herdr-bin=<ROOT>/{executable}")
    for root in (case.python_root, case.rust_root):
        shutil.copyfile(root / "fake-herdr", root / executable)
        (root / executable).chmod(0o700)
    outcomes = harness.invoke(case, (
        "start", "worker", "--effort", "medium", "--harness-arg=--yolo", "--cwd", "<ROOT>", "--workspace-id", "w1", *common,
    ))
    report.require("primary/stop/quoted-globals/start", all(outcome.returncode == 0 for outcome in outcomes),
                   f"fixture could not start with literal globals: {outcomes!r}")
    if any(outcome.returncode != 0 for outcome in outcomes):
        return
    _change(case, {"empty_shell": True, "sessionless": True})
    refused = harness.invoke(case, ("stop", "worker", *common))
    commands = [_stop_recovery_arguments(outcome) for outcome in refused]
    tokens = [
        json.loads((root / registry / "agents/worker/agent.json").read_text(encoding="utf-8"))["token"]
        for root in (case.python_root, case.rust_root)
    ]
    report.require(
        "primary/stop/quoted-globals/advice",
        all(outcome.returncode == 75 for outcome in refused)
        and all(
            arguments is not None
            and _option_values(arguments, "--registry") == [f"<ROOT>/{registry}"]
            and _option_values(arguments, "--herdr-bin") == [f"<ROOT>/{executable}"]
            and _option_values(arguments, "--expected-token") == [_printed_token(token)]
            for arguments, token in zip(commands, tokens, strict=True)
        ),
        f"quoted recovery advice changed a literal value: {refused!r}",
    )
    recovered = [
        harness._invoke_one(command, root, arguments[1:])
        if arguments is not None else Outcome(1, "", "missing recovery command")
        for command, root, arguments in zip(
            (harness.python, harness.rust), (case.python_root, case.rust_root), commands, strict=True,
        )
    ]
    report.require(
        "primary/stop/quoted-globals/execute",
        all(outcome.returncode == 0 for outcome in recovered)
        and all(not (root / registry / "agents/worker").exists()
                and _state(root).get("closed_panes") == [_fixture_identity(root)[0]]
                and len(list((root / registry / "archive").glob("*/agent.json"))) == 1
                for root in (case.python_root, case.rust_root)),
        f"printed advice could not recover the selected registry: {recovered!r}",
    )


def _adoption(harness: Harness, report: Report) -> None:
    case = harness.case("primary-adoption")
    common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
    python, _ = _pair(harness, report, case, "primary/adopt/register", (
        "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "codex", "--session", "session-1", *common,
    ))
    adopted = _json(python)
    report.require("primary/adopt/metadata", isinstance(adopted, dict)
                   and all(adopted.get(key) == value for key, value in {
                       "name": "foreign", "adapter": "herdr-foreign", "mode": "interactive",
                       "backend": "herdr", "pane_id": "w1:p1", "tab_id": "w1:t1",
                       "workspace_id": "w1", "session_agent": "codex",
                       "session_value": "session-1", "capabilities": _ADOPTED_CAPABILITIES,
                   }.items()), f"adoption lost exact live identity: {adopted!r}")
    report.require(
        "primary/adopt/shell-identity-schema",
        isinstance(adopted, dict)
        and _valid_foreign_shell_identity(adopted.get("foreign_shell_identity")),
        f"adoption did not retain the exact six-field shell identity: {adopted!r}",
    )
    for command in (("status", "foreign"), ("list",),
                    ("wait", "foreign", "--timeout", "0")):
        _pair(harness, report, case, f"primary/adopt/{command[0]}", (*command, *common))
    _pair(harness, report, case, "primary/adopt/send",
          ("send", "foreign", "retained request", "--message-id", "adopted-1", *common))
    _pair(harness, report, case, "primary/adopt/read", ("read", "foreign", *common))
    _pair(harness, report, case, "primary/adopt/bind",
          ("bind-session", "foreign", "session-1", *_GOAL_COMMAND, *common))
    _pair(harness, report, case, "primary/adopt/pause", ("pause", "foreign", *common))
    _pair(harness, report, case, "primary/adopt/resume", ("resume", "foreign", *common))
    _pair(harness, report, case, "primary/adopt/attach", ("attach", "foreign", *common))
    python, _ = _pair(harness, report, case, "primary/adopt/unregister",
                      ("stop", "foreign", *common))
    stopped = _json(python)
    report.require("primary/adopt/runtime-preserved", isinstance(stopped, dict)
                   and stopped.get("runtime_preserved") is True
                   and stopped.get("pane_closed") is False
                   and stopped.get("tab_closed") is False
                   and all(not _state(root).get("closed")
                           and not _state(root).get("closed_panes")
                           and not (root / "registry/agents/foreign").exists()
                           and len(list((root / "registry/archive").glob("*/agent.json"))) == 1
                           and len(list((root / "registry/archive").glob(
                               "*/queue/processed/adopted-1.json"))) == 1
                           for root in (case.python_root, case.rust_root)),
                   f"unregister mutated a foreign runtime or lost durable state: {stopped!r}")

    # #2981: a successor seat started in the same cwd reports
    # session-1 live on its new pane, so an explicit bind transfers
    # the session from the archived foreign record in both editions.
    # The successor starts sessionless (a start reporting the
    # archived-owned session refuses at launch recording), then its
    # pane reports session-1 for the bind's live proof.
    _change(case, {"sessionless": True})
    _pair(harness, report, case, "primary/adopt/successor", (
        "start", "successor", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "codex", *common,
    ))
    _change(case, {"sessionless": False})
    python, _ = _pair(harness, report, case, "primary/adopt/transfer",
                      ("bind-session", "successor", "session-1", *common))
    transferred = _json(python)
    report.require(
        "primary/adopt/transfer/from",
        isinstance(transferred, dict)
        and isinstance(transferred.get("transferred_from"), list)
        and transferred["transferred_from"]
        and transferred["transferred_from"][0].get("name") == "foreign",
        f"bind did not report the archived transfer: {transferred!r}",
    )
    report.require(
        "primary/adopt/transfer/cleared",
        all(
            (lambda saved: saved.get("session_value") is None
             and saved.get("session_agent") is None
             and saved.get("native_session") is None)(
                json.loads(next((root / "registry/archive").glob("*/agent.json")).read_text())
            )
            and any(
                json.loads(line).get("relation") == "session-transferred"
                for line in (root / "registry/.lineage/foreign/entries.jsonl")
                .read_text().splitlines() if line.strip()
            )
            for root in (case.python_root, case.rust_root)
        ),
        "archived owner was not cleared with lineage in both editions",
    )

    # #2981 cross-seat: the same live-pane evidence under a different
    # canonical cwd is not a same-seat transfer. Both editions refuse
    # with the registered-owner error and leave every record untouched.
    cross_seat = harness.case("primary-adoption-cross-seat")
    _pair(harness, report, cross_seat, "primary/adopt/cross-seat/register", (
        "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "codex", "--session", "session-1", *common,
    ))
    _pair(harness, report, cross_seat, "primary/adopt/cross-seat/unregister",
          ("stop", "foreign", *common))
    for root in (cross_seat.python_root, cross_seat.rust_root):
        elsewhere = root / "elsewhere"
        elsewhere.mkdir(mode=0o700)
        path = next((root / "registry/archive").glob("*/agent.json"))
        document = json.loads(path.read_text(encoding="utf-8"))
        document["cwd"] = str(elsewhere)
        path.write_text(json.dumps(document), encoding="utf-8")
    _change(cross_seat, {"sessionless": True})
    _pair(harness, report, cross_seat, "primary/adopt/cross-seat/successor", (
        "start", "successor", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "codex", *common,
    ))
    _change(cross_seat, {"sessionless": False})
    before = {
        root: (
            next((root / "registry/archive").glob("*/agent.json")).read_bytes(),
            (root / "registry/agents/successor/agent.json").read_bytes(),
            (lineage.read_bytes() if (lineage := root
             / "registry/.lineage/foreign/entries.jsonl").exists() else None),
        )
        for root in (cross_seat.python_root, cross_seat.rust_root)
    }
    outcomes = _pair(harness, report, cross_seat, "primary/adopt/cross-seat/refuse",
                     ("bind-session", "successor", "session-1", *common), 75)
    report.require(
        "primary/adopt/cross-seat/registered-owner",
        all("native session is already registered as" in outcome.stderr
            and "foreign" in outcome.stderr for outcome in outcomes),
        f"cross-seat bind did not name the registered owner: {outcomes!r}",
    )
    report.require(
        "primary/adopt/cross-seat/intact",
        all(
            next((root / "registry/archive").glob("*/agent.json")).read_bytes()
            == archived_before
            and (root / "registry/agents/successor/agent.json").read_bytes()
            == successor_before
            and ((root / "registry/.lineage/foreign/entries.jsonl").read_bytes()
                 if (root / "registry/.lineage/foreign/entries.jsonl").exists()
                 else None) == lineage_before
            and (lambda saved: saved.get("cwd") == str(root / "elsewhere")
                 and saved.get("session_agent") == "codex"
                 and saved.get("session_value") == "session-1"
                 and isinstance(saved.get("native_session"), dict)
                 and saved["native_session"].get("value") == "session-1")(
                     json.loads(archived_before))
            for root, (archived_before, successor_before, lineage_before)
            in before.items()
        ),
        "cross-seat refusal transferred or mutated a record in an edition",
    )

    retirement_cases: tuple[tuple[str, Mapping[str, object], int], ...] = (
        ("absent-idle", {"empty_shell": True}, 0),
        (
            "absent-restart-during-capture",
            {"empty_shell": True, "restart_agent_on_read": True},
            75,
        ),
        (
            "absent-leaves-idle-during-capture",
            {"empty_shell": True, "leave_idle_shell_on_read": True},
            75,
        ),
        ("live-moved-tab", {"tab_id": "w1:moved"}, 0),
        ("absent-moved-tab", {"empty_shell": True, "tab_id": "w1:moved"}, 75),
    )
    for label, changed_state, expected in retirement_cases:
        retirement = harness.case(f"primary-adoption-retire-{label}")
        _pair(harness, report, retirement, f"primary/adopt/{label}/register", (
            "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
            "--cwd", "<ROOT>", "--harness", "codex", "--session", "session-1",
            *common,
        ))
        _change(retirement, changed_state)
        _pair(
            harness,
            report,
            retirement,
            f"primary/adopt/{label}/stop",
            ("stop", "foreign", *common),
            expected,
        )
        report.require(
            f"primary/adopt/{label}/state",
            all(
                not _state(root).get("closed")
                and not _state(root).get("closed_panes")
                and (root / "registry/agents/foreign").exists() == (expected != 0)
                for root in (retirement.python_root, retirement.rust_root)
            ),
            f"foreign runtime mutation or registry outcome diverged for {label}",
        )

    replacement_shell = {
        "fixture_shell_pid": harness.replacement_shell.pid,
        "fixture_shell_executable": harness.fixture_shell_executable,
    }
    for label, initial_state, session_arguments in (
        ("live-replaced-shell", {}, ("--session", "session-1")),
        ("sessionless-live-replaced-shell", {"sessionless": True}, ()),
    ):
        replacement_case = harness.case(f"primary-adoption-retire-{label}", initial_state)
        _pair(harness, report, replacement_case, f"primary/adopt/{label}/register", (
            "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
            "--cwd", "<ROOT>", "--harness", "codex", *session_arguments, *common,
        ))
        _change(replacement_case, replacement_shell)
        _pair(
            harness,
            report,
            replacement_case,
            f"primary/adopt/{label}/stop",
            ("stop", "foreign", *common),
            75,
        )
        report.require(
            f"primary/adopt/{label}/preserved",
            all(
                (root / "registry/agents/foreign/agent.json").is_file()
                and not _state(root).get("closed")
                and not _state(root).get("closed_panes")
                for root in (replacement_case.python_root, replacement_case.rust_root)
            ),
            f"live replacement was archived or its runtime was mutated for {label}",
        )

    legacy_live = harness.case("primary-adoption-retire-live-legacy")
    _pair(harness, report, legacy_live, "primary/adopt/live-legacy/register", (
        "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
        "--cwd", "<ROOT>", "--harness", "codex", "--session", "session-1", *common,
    ))
    for root in (legacy_live.python_root, legacy_live.rust_root):
        path = root / "registry/agents/foreign/agent.json"
        document = json.loads(path.read_text(encoding="utf-8"))
        del document["foreign_shell_identity"]
        path.write_text(json.dumps(document), encoding="utf-8")
    _pair(
        harness,
        report,
        legacy_live,
        "primary/adopt/live-legacy/stop",
        ("stop", "foreign", *common),
        75,
    )
    report.require(
        "primary/adopt/live-legacy/preserved",
        all(
            (root / "registry/agents/foreign/agent.json").is_file()
            and not _state(root).get("closed")
            and not _state(root).get("closed_panes")
            for root in (legacy_live.python_root, legacy_live.rust_root)
        ),
        "live legacy record was automatically retired or its runtime was mutated",
    )

    mismatch_cases: tuple[tuple[str, Mapping[str, object], tuple[str, ...]], ...] = (
        ("non-agent", {"harness": None}, ()),
        ("harness", {}, ("--harness", "claude")),
        ("workspace", {}, ("--workspace", "wrong")),
        ("session", {}, ("--session", "wrong-session")),
    )
    for label, state, replacement in mismatch_cases:
        mismatch = harness.case(f"primary-adoption-{label}", state)
        arguments = [
            "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
            "--cwd", "<ROOT>", "--harness", "codex", *common,
        ]
        option = replacement[0] if replacement else None
        if option is not None:
            index = arguments.index(option) if option in arguments else -1
            if index >= 0:
                arguments[index:index + 2] = replacement
            else:
                arguments.extend(replacement)
        outcomes = harness.invoke(mismatch, arguments)
        report.require(f"primary/adopt/refuse-{label}", all(
            outcome.returncode == 75 for outcome in outcomes
        ) and all(not (root / "registry/agents/foreign").exists()
                  and not _state(root).get("closed")
                  for root in (mismatch.python_root, mismatch.rust_root)),
            f"identity mismatch was adopted or mutated: {outcomes!r}")

    for label, producer, consumer in (
        ("python-rust", harness.python, harness.rust),
        ("rust-python", harness.rust, harness.python),
    ):
        interop = harness.case(f"primary-adoption-interop-{label}")
        root = interop.python_root
        adopted = harness._invoke_one(producer, root, (
            "adopt", "foreign", "--pane", "w1:p1", "--workspace", "project",
            "--cwd", "<ROOT>", "--harness", "codex", *common,
        ))
        status = harness._invoke_one(consumer, root, ("status", "foreign", *common))
        sent = harness._invoke_one(consumer, root, (
            "send", "foreign", "cross-engine adopted request", *common,
        ))
        _change(interop, {"empty_shell": True})
        stopped = harness._invoke_one(consumer, root, ("stop", "foreign", *common))
        report.require(f"primary/adopt/interop-{label}", all(
            outcome.returncode == 0 for outcome in (adopted, status, sent, stopped)
        ) and _submitted(root) == ["cross-engine adopted request"]
            and not _state(root).get("closed") and not _state(root).get("closed_panes")
            and len(list((root / "registry/archive").glob("*/agent.json"))) == 1,
            f"adopted record was not safely portable between editions: "
            f"{(adopted, status, sent, stopped)!r}")


def _outcome_field(outcome: Outcome) -> object:
    value = _json(outcome)
    return value.get("outcome") if isinstance(value, dict) else None


def _rename_binding_operation_id(
    channel_id: str, thread_id: str, root_message_id: str, journal_id: str, body: str,
) -> str:
    """One rename notice's operation id (#2818): the row, its journal,
    and the body, as both editions compute it. The journal is drawn
    per rename, so two roots queue different ids for one wording;
    each is checked against its own journal instead."""
    digest = hashlib.sha256(
        b"agentctl-rename-binding-notice\0"
        + b"\0".join(part.encode("utf-8") for part in
                      (channel_id, thread_id, root_message_id, journal_id, body))).digest()
    raw = bytearray(digest[:16])
    raw[6] = (raw[6] & 0x0F) | 0x40
    raw[8] = (raw[8] & 0x3F) | 0x80
    shown = raw.hex()
    return f"{shown[:8]}-{shown[8:12]}-{shown[12:16]}-{shown[16:20]}-{shown[20:]}"


def _chat_binding_id(
    channel_id: str, thread_id: str, root_message_id: str, opened_at_millis: int,
) -> str:
    """One binding row's id (#3056), as the Rust bridge computes it:
    length-prefixed channel, thread, and root, then the opened time."""
    raw = b"agentctl-chat-binding-health/binding/v1\0"
    for field in (channel_id, thread_id, root_message_id):
        encoded = field.encode("utf-8")
        raw += len(encoded).to_bytes(8, "big") + encoded
    raw += opened_at_millis.to_bytes(8, "big")
    return f"sha256:{hashlib.sha256(raw).hexdigest()}"


def _chat_skill_links(harness: Harness, report: Report) -> None:
    """Doctor's chat skill check (#3136): a bridged team without the
    skill earns one row per path in both editions, in one wording, and
    the shape setup writes is clean. No record stands in either
    registry, so the registry findings are the whole report."""
    common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/.agentctl")
    case = harness.case(
        "chat-skill-links",
        state={"empty_environment": ["AGENTCTL_CHAT_BRIDGE_INDEX"]})
    _pair(harness, report, case, "identity/chat-skill-unbridged", ("doctor", *common))
    for root in (case.python_root, case.rust_root):
        bridge = root / ".agentctl/bridges/bridge-a"
        (bridge / "requests").mkdir(parents=True)
        (bridge / "replies").mkdir()
        for directory in (bridge, bridge / "requests", bridge / "replies"):
            directory.chmod(0o700)
        (bridge / "bridge.json").write_text(json.dumps({
            "version": 1,
            "config": {
                "subscription_plugin": "fixture",
                "channel_ids": ["spaces/example"],
                "allowed_senders": ["users/owner"],
                "agent_name": "coordinator",
                "agent_label": "coordinator",
                "outbound_enabled": False,
                "ack_reaction": None,
            },
        }), encoding="utf-8")
        (bridge / "bridge.json").chmod(0o600)
    missing = _pair(harness, report, case, "identity/chat-skill-missing",
                    ("doctor", *common), expected=1)
    report.require("identity/chat-skill-missing-rows", all(
        isinstance(document := _json(outcome), dict)
        and [(row.get("path"), row.get("problem"))
             for row in cast(list[dict[str, object]], document["registry"])]
        == [(".agents/skills/agentctl-chat", "missing"),
            (".claude/skills/agentctl-chat", "missing")]
        for outcome in missing), f"missing={missing!r}")
    for root in (case.python_root, case.rust_root):
        skill = root / "suite/skills/agentctl-chat"
        skill.mkdir(parents=True)
        (skill / "SKILL.md").write_text(
            "---\nname: agentctl-chat\ndescription: a fixture skill\n---\n\nBody.\n",
            encoding="utf-8")
        # User-level links alone pass: the harness already points both
        # skill-directory overrides and XDG_CONFIG_HOME into the case.
        for home in ("skill-homes/codex", "skill-homes/claude"):
            (root / home).mkdir(parents=True, exist_ok=True)
            (root / home / "agentctl-chat").symlink_to(skill)
    _pair(harness, report, case, "identity/chat-skill-user-linked", ("doctor", *common))
    for root in (case.python_root, case.rust_root):
        # A broken user link is named as one, in one wording, rather
        # than reported as a missing skill. The row carries the user
        # path, which the harness normalises to the case root.
        (root / "skill-homes/claude/agentctl-chat").unlink()
        (root / "skill-homes/claude/agentctl-chat").symlink_to(root / "gone")
    _pair(harness, report, case, "identity/chat-skill-user-broken",
          ("doctor", *common), expected=1)
    for root in (case.python_root, case.rust_root):
        for home in ("skill-homes/codex", "skill-homes/claude"):
            (root / home / "agentctl-chat").unlink()
        skill = root / "suite/skills/agentctl-chat"
        (root / ".agents/skills").mkdir(parents=True)
        (root / ".agents/skills/agentctl-chat").symlink_to(skill)
        (root / ".claude").mkdir()
        (root / ".claude/skills").symlink_to("../.agents/skills")
    _pair(harness, report, case, "identity/chat-skill-linked", ("doctor", *common))


def _identity_and_rename(harness: Harness, report: Report) -> None:
    """Anchors, per-effect identity checks, rename, doctor, and cross-edition rename recovery."""
    _chat_skill_links(harness, report)
    common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
    case = harness.case("identity-rename")
    if not _start(harness, report, case, "identity/start", "--harness", "claude"):
        return
    python, _ = _pair(harness, report, case, "identity/status", ("status", "worker", *common))
    status = _json(python)
    report.require("identity/anchored", isinstance(status, dict)
                   and status.get("terminal_id") == "term-1"
                   and isinstance(status.get("harness_identity"), dict)
                   and status["harness_identity"].get("pid") == "<PID>"
                   and status["harness_identity"].get("version") == 1,
                   f"start did not pin terminal and harness: {status!r}")
    doctor_python, doctor_rust = _pair(harness, report, case, "identity/doctor-clean", ("doctor", *common))
    # #2124 (owner decision 326): `native_session_duplicates` is an
    # intended Rust-only doctor key, excluded from the compared form in
    # `_normalize`; pin its presence per edition here instead.
    report.require(
        "identity/doctor-native-session-duplicates-rust-only",
        isinstance(doctor_report := json.loads(doctor_rust.stdout), dict)
        and doctor_report.get("native_session_duplicates") == []
        and "native_session_duplicates" not in json.loads(doctor_python.stdout),
        f"doctor's Rust-only duplicates key diverged: python={doctor_python!r} rust={doctor_rust!r}",
    )
    _pair(harness, report, case, "identity/rename", ("rename", "worker", "reviewer", *common))
    report.require("identity/rename-presentation", all(
        _state(root).get("name") == "reviewer" and _state(root).get("tab_label") == "reviewer"
        and (root / "registry" / "agents" / "reviewer" / "agent.json").exists()
        and not (root / "registry" / "agents" / "worker").exists()
        for root in (case.python_root, case.rust_root)), "rename left a stale name or label")
    _pair(harness, report, case, "identity/send-renamed", ("send", "reviewer", "after rename", *common))
    report.require("identity/send-renamed-delivered", all(
        _submission_count(root, "after rename") == 1 for root in (case.python_root, case.rust_root)),
        "send after rename was not delivered exactly once")
    _change(case, {"input_expect": True})
    _pair(harness, report, case, "identity/send-expect", ("send", "reviewer", "with expect", *common))
    pastes = [[call for call in cast(list[list[str]], _state(root)["calls"])
               if call[:2] == ["pane", "send-text"]] for root in (case.python_root, case.rust_root)]
    report.require("identity/expect-flag-used", all(
        calls and calls[-1][:4] == ["pane", "send-text", "--expect-terminal",
                                    _fixture_identity(root)[1]]
        for calls, root in zip(pastes, (case.python_root, case.rust_root), strict=True)),
        f"an advertised input-expect capability was not used: {pastes!r}")
    _change(case, {"input_expect": False, "tab_label": "retitled"})
    outcomes = harness.invoke(case, ("send", "reviewer", "after drift", *common))
    report.require("identity/label-drift-refused", all(
        outcome.returncode == 75 and _outcome_field(outcome) == "pending" for outcome in outcomes)
        and all(_submission_count(root, "after drift") == 0
                for root in (case.python_root, case.rust_root)),
        f"label drift did not keep the message pending: {outcomes!r}")
    outcomes = harness.invoke(case, ("doctor", *common))
    report.require("identity/doctor-drift", all(outcome.returncode == 1 for outcome in outcomes)
                   and _json_agree(outcomes[0], outcomes[1], harness.same_edition),
                   f"doctor disagreed on drift: {outcomes!r}")
    _pair(harness, report, case, "identity/doctor-repair", ("doctor", "--repair-labels", *common))
    report.require("identity/repaired-label", all(
        _state(root).get("tab_label") == "reviewer" for root in (case.python_root, case.rust_root)),
        "label repair did not restore the label")
    # An interrupted rename by one edition is finished by the other, on the same registry.
    for first, second, root in ((harness.python, harness.rust, case.python_root),
                                (harness.rust, harness.python, case.rust_root)):
        state = _state(root)
        state["fail_tab_rename_once"] = True
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        crashed = harness._invoke_one(first, root, ("rename", "reviewer", "lead", *common))
        blocked = harness._invoke_one(second, root, ("send", "lead", "blocked", *common))
        finished = harness._invoke_one(second, root, ("rename", "reviewer", "lead", *common))
        record = json.loads((root / "registry" / "agents" / "lead" / "agent.json").read_text(encoding="utf-8")) \
            if (root / "registry" / "agents" / "lead" / "agent.json").exists() else {}
        history = record.get("name_history", []) if isinstance(record, dict) else []
        report.require(f"identity/cross-recovery/{root.parent.name}",
                       crashed.returncode != 0 and blocked.returncode != 0
                       and finished.returncode == 0
                       and [entry.get("name") for entry in history] == ["worker", "reviewer"]
                       and not list((root / "registry" / ".renames").glob("*.json"))
                       and _state(root).get("tab_label") == "lead",
                       f"crashed={crashed!r} blocked={blocked!r} finished={finished!r} history={history!r}")
    # Chat-binding guard (#2818 agentctl-rename-binding-guard): the same
    # Rust-bridge binding document in each root refuses a plain rename
    # with exit 1 in both editions, then --move-bindings carries it and
    # queues one notice in one wording, each under the identity its
    # own journal gives it. The stamps differ on purpose (#3060
    # chat-authorship-events, rule 7): authorship is Rust-only, so a
    # standing notice file a Python rename queued carries no author
    # block and reads unknown, while the Rust rename stamps its own
    # notice bridge/binding_notice with the exact row's binding id.
    # Both files are asserted whole below, never normalised to their
    # common keys.
    for root in (case.python_root, case.rust_root):
        record = json.loads(
            (root / "registry/agents/lead/agent.json").read_text(encoding="utf-8"))
        bridge = root / "registry/bridges/bridge-a"
        (bridge / "requests").mkdir(parents=True)
        (bridge / "replies").mkdir()
        for directory in (bridge, bridge / "requests", bridge / "replies"):
            directory.chmod(0o700)
        (bridge / "bridge.json").write_text(json.dumps({
            "version": 1,
            "config": {
                "subscription_plugin": "fixture",
                "channel_ids": ["spaces/example"],
                "allowed_senders": ["users/owner"],
                "agent_name": "coordinator",
                "agent_label": "coordinator",
                "outbound_enabled": False,
                "ack_reaction": None,
            },
        }), encoding="utf-8")
        (bridge / "bridge.json").chmod(0o600)
        (bridge / "thread-bindings.json").write_text(json.dumps({
            "schema": "agentctl-chat-bindings/v1",
            "bindings": [{
                "channel_id": "spaces/example",
                "thread_id": "spaces/example/threads/one",
                "agent_name": "lead",
                "agent_token": record["token"],
                "root_message_id": "spaces/example/messages/root-one",
                "opened_at_millis": 1_700_000_000_123,
                "state": "active",
                "parent_notice_id": "chat-bind-one",
                "parent_notified": True,
                "opened_by": "owner-bang",
            }],
        }), encoding="utf-8")
        (bridge / "thread-bindings.json").chmod(0o600)
    refused = _pair(harness, report, case, "identity/rename-binding-refused",
                    ("rename", "lead", "chief", *common), expected=1)
    report.require("identity/rename-binding-refusal-text", all(
        "rename refused: agent 'lead' has 1 active chat binding:" in outcome.stderr
        and "spaces/example/threads/one" in outcome.stderr
        and "--move-bindings" in outcome.stderr and "--end-bindings" in outcome.stderr
        for outcome in refused), f"refused={refused!r}")
    _pair(harness, report, case, "identity/rename-move-bindings",
          ("rename", "lead", "chief", "--move-bindings", *common))
    notices = []
    identified = []
    for root in (case.python_root, case.rust_root):
        bridge = root / "registry/bridges/bridge-a"
        rows = json.loads(
            (bridge / "thread-bindings.json").read_text(encoding="utf-8"))["bindings"]
        posts = sorted((bridge / "bang-posts").glob("*.json"))
        queued = [json.loads(post.read_text(encoding="utf-8")) for post in posts] \
            if rows[0]["agent_name"] == "chief" and rows[0]["state"] == "active" else []
        notices.append(queued)
        chief = root / "registry/agents/chief/agent.json"
        record = json.loads(chief.read_text(encoding="utf-8")) if chief.exists() else {}
        history = record.get("name_history") if isinstance(record, dict) else None
        journal = history[-1].get("journal_id") \
            if isinstance(history, list) and history and isinstance(history[-1], dict) else None
        identified.append(
            isinstance(journal, str) and len(queued) == 1
            and rows[0].get("pending_notice") == {
                "key": f"rename:{journal}",
                "operation_id": queued[0]["operation_id"],
                "body": queued[0]["body"],
            }
            and posts[0].name == f"{queued[0]['operation_id']}.json"
            and queued[0]["operation_id"] == _rename_binding_operation_id(
                rows[0]["channel_id"], rows[0]["thread_id"],
                rows[0]["root_message_id"], journal, queued[0]["body"]))
    shared_notice = {
        "channel_id": "spaces/example",
        "thread_id": "spaces/example/threads/one",
        "body": ("[agentctl] lead was renamed to chief. This thread is now "
                 "bound to chief; messages here go to chief."),
    }
    shown = [[{key: value for key, value in notice.items() if key != "operation_id"}
              for notice in edition] for edition in notices]
    report.require("identity/rename-binding-moved",
                   all(identified) and shown == [
                       # Python: no producer, so no author block and no
                       # binding id; the standing file reads unknown.
                       [shared_notice],
                       # Rust: the same notice, stamped for its row.
                       [{**shared_notice,
                         "author": {"kind": "bridge", "origin": "binding_notice",
                                    "agent": None, "generation": None},
                         "binding_id": _chat_binding_id(
                             "spaces/example", "spaces/example/threads/one",
                             "spaces/example/messages/root-one", 1_700_000_000_123)}],
                   ],
                   f"notices={notices!r} identified={identified!r}")
    _retire_fixture_processes(case, report)


def _invalid_cli(harness: Harness, report: Report) -> None:
    case = harness.case("primary-invalid-cli")
    for label, arguments in (
        ("unknown", ("unknown", *FIXTURE_HERDR)), ("missing-name", ("status", *FIXTURE_HERDR)),
        ("missing-message", ("send", "worker", *FIXTURE_HERDR)),
        ("empty-message", ("send", "worker", "", *FIXTURE_HERDR)),
        ("blank-message", ("send", "worker", " \n\t", *FIXTURE_HERDR)),
        ("empty-goal", ("goal", "worker", "", *FIXTURE_HERDR)),
        ("abbreviation", ("start", "worker", "--work", "w1", *FIXTURE_HERDR)),
        ("nonfinite", ("send", "worker", "text", "--ready-timeout", "nan", *FIXTURE_HERDR)),
        ("zero-working", ("send", "worker", "text", "--working-timeout", "0", *FIXTURE_HERDR)),
        ("zero-startup", ("start", "worker", "--startup-timeout", "0", *FIXTURE_HERDR)),
        ("environment-missing-equals", ("start", "worker", "--env", "MISSING_EQUALS", *FIXTURE_HERDR)),
        ("environment-empty-name", ("start", "worker", "--env", "=value", *FIXTURE_HERDR)),
        ("environment-invalid-name", ("start", "worker", "--env", "BAD-NAME=value", *FIXTURE_HERDR)),
        ("zero-lines", ("read", "worker", "--lines", "0", *FIXTURE_HERDR)),
        ("underscore-count", ("read", "worker", "--lines", "1_0", *FIXTURE_HERDR)),
        ("unicode-time", ("wait", "worker", "--timeout", "١.0", *FIXTURE_HERDR)),
        ("prompt-conflict", ("send", "worker", "text", "--file", "file.txt", *FIXTURE_HERDR)),
        ("bad-goal-command", ("goal", "worker", "--goal-command-json", "[]", *FIXTURE_HERDR)),
        ("missing-global-value", ("--registry", "--help")),
        ("wrong-command-option", ("status", "worker", "--brief", "text", *FIXTURE_HERDR)),
        ("legacy-recovery-missing-token", (
            "stop", "worker", "--recover-legacy-adoption",
            "--expected-record-sha256", "0" * 64, *FIXTURE_HERDR,
        )),
        ("legacy-recovery-missing-hash", (
            "stop", "worker", "--recover-legacy-adoption",
            "--expected-token", "generation", *FIXTURE_HERDR,
        )),
        ("legacy-hash-without-recovery", (
            "stop", "worker", "--expected-record-sha256", "0" * 64, *FIXTURE_HERDR,
        )),
        ("stop-missing-name", (*_COMMON, "stop")),
        ("stop-unknown-option", (*_COMMON, "stop", "worker", "--unrecognized")),
        ("stop-missing-option-value", (*_COMMON, "stop", "worker", "--expected-token")),
    ):
        outcomes = harness.invoke(case, arguments)
        report.require(f"primary/cli/{label}", all(outcome.returncode == 2
                       and "traceback" not in outcome.stderr.lower() and "panicked" not in outcome.stderr.lower()
                       for outcome in outcomes), f"invalid invocation was not a clean usage error: {outcomes!r}")
        if arguments and (arguments[0] == "stop" or label.startswith("stop-")):
            report.require(f"primary/cli/{label}/recovery-command",
                           all(_stop_recovery_arguments(outcome) is not None for outcome in outcomes),
                           f"stop usage refusal omitted recovery advice: {outcomes!r}")
        if label.startswith("stop-"):
            report.require(
                f"primary/cli/{label}/recovery-globals",
                all(
                    (recovery := _stop_recovery_arguments(outcome)) is not None
                    and recovery[-1] == "doctor"
                    and _option_values(recovery, "--registry") == ["<ROOT>/registry"]
                    and _option_values(recovery, "--herdr-bin") == ["<ROOT>/fake-herdr"]
                    for outcome in outcomes
                ),
                f"stop syntax advice lost parsed globals or inferred a target: {outcomes!r}",
            )
    report.require("primary/cli/no-registry-side-effect", all(not (root / ".agentctl").exists()
                   for root in (case.python_root, case.rust_root)), "invalid syntax created persistent state")


def _seed_layout_one(root: Path, names: Sequence[str]) -> None:
    """A registry in layout 1, as builds before #593 registry-agents-subdir wrote it: one
    directory per agent beside the fixed files, and two lock files per agent."""
    registry = root / "registry"
    registry.mkdir(mode=0o700, exist_ok=True)
    registry.chmod(0o700)
    for name in names:
        directory = registry / name
        directory.mkdir(mode=0o700)
        # The pre-profile record shape of _legacy_adopted_registry_and_queue.
        record = {
            "name": name, "token": f"{name}-token", "harness": "codex", "cwd": str(root),
            "created_at": 1.0, "schema": 1, "lifecycle": "running", "workspace_id": "w1",
            "tab_id": "w1:t1", "pane_id": f"w1:p-{name}", "session_agent": "codex",
            "session_value": f"session-{name}", "model": None, "resume": None, "arguments": [],
            "error": None, "goal": None, "goal_delivery": None, "goal_session_id": None,
            "goal_command": None, "goal_messages": {}, "goal_message_id": None,
            "adapter": "herdr-foreign", "mode": "interactive", "backend": "herdr",
            "paused": False, "runtime_home": None,
        }
        (directory / "agent.json").write_text(json.dumps(record, sort_keys=True) + "\n", encoding="utf-8")
        (directory / "agent.json").chmod(0o600)
        for lock in (f".{name}.lock", f".{name}.rank.lock"):
            (registry / lock).write_bytes(b"")
            (registry / lock).chmod(0o600)
    for fixed in (".identity.lock", ".coordinator.lock", ".gone.lock"):
        (registry / fixed).write_bytes(b"")
        (registry / fixed).chmod(0o600)


def _layout_report(outcome: Outcome, root: Path) -> object:
    """A migrate-layout report with the edition's own registry path normalized."""
    value = _json(outcome)
    if isinstance(value, dict) and isinstance(value.get("registry"), str):
        value = {**value, "registry": value["registry"].replace(str(root), "<ROOT>")}
    return value


def _top_level(root: Path) -> list[str]:
    return sorted(path.name for path in (root / "registry").iterdir())


def _registry_layout_migration(harness: Harness, report: Report) -> None:
    """Both editions migrate a layout-1 registry identically, idempotently, and read each
    other's result (#593 registry-agents-subdir)."""
    case = harness.case("primary-registry-layout-migration")
    roots = (case.python_root, case.rust_root)
    for root in roots:
        _seed_layout_one(root, ("alpha", "beta"))
    dry = harness.invoke(case, ("migrate-layout", *_COMMON))
    dry_reports = [_layout_report(outcome, root) for outcome, root in zip(dry, roots, strict=True)]
    report.require(
        "primary/layout/dry-run",
        all(outcome.returncode == 0 for outcome in dry)
        and _paired_agree(dry_reports[0], dry_reports[1], harness.same_edition)
        and isinstance(dry_reports[0], dict)
        and dry_reports[0].get("would_move") == ["alpha", "beta"]
        and dry_reports[0].get("would_remove_lock_files") == 5
        and dry_reports[0].get("layout_before") == "1"
        and all((root / "registry/alpha/agent.json").is_file() and not (root / "registry/agents").exists()
                for root in roots),
        f"the dry runs differ or changed the registry: {dry!r}",
    )
    applied = harness.invoke(case, ("migrate-layout", "--apply", *_COMMON))
    applied_reports = [_layout_report(outcome, root) for outcome, root in zip(applied, roots, strict=True)]
    report.require(
        "primary/layout/apply",
        all(outcome.returncode == 0 for outcome in applied)
        and _paired_agree(applied_reports[0], applied_reports[1], harness.same_edition)
        and isinstance(applied_reports[0], dict)
        and applied_reports[0].get("moved") == ["alpha", "beta"]
        and applied_reports[0].get("removed_lock_files") == 5
        and applied_reports[0].get("layout") == "2"
        and all(_top_level(root) == [".coordinator.lock", ".identity.lock", ".renames", "agents", "aliases", "locks"]
                for root in roots)
        and (case.python_root / "registry/.renames/upgrade-agentctl-registry-layout-2").read_bytes()
        == (case.rust_root / "registry/.renames/upgrade-agentctl-registry-layout-2").read_bytes()
        and (case.python_root / "registry/agents/agent.json").read_bytes()
        == (case.rust_root / "registry/agents/agent.json").read_bytes()
        and all(
            (root / "registry/agents/alpha/agent.json").read_bytes()
            == json.dumps(json.loads((root / "registry/agents/alpha/agent.json").read_text(encoding="utf-8")),
                          sort_keys=True).encode() + b"\n"
            for root in roots
        ),
        f"the editions migrated differently: {applied!r}",
    )
    again = harness.invoke(case, ("migrate-layout", "--apply", *_COMMON))
    again_reports = [_layout_report(outcome, root) for outcome, root in zip(again, roots, strict=True)]
    report.require(
        "primary/layout/idempotent",
        all(outcome.returncode == 0 for outcome in again)
        and _paired_agree(again_reports[0], again_reports[1], harness.same_edition)
        and isinstance(again_reports[0], dict)
        and again_reports[0].get("moved") == []
        and again_reports[0].get("removed_lock_files") == 0,
        f"a second migration changed something: {again!r}",
    )
    # Each edition reads the registry the other one migrated, and both read layout 1 unmoved.
    crossed = (
        harness._invoke_one(harness.rust, case.python_root, ("status", "alpha", *_COMMON)),
        harness._invoke_one(harness.python, case.rust_root, ("status", "alpha", *_COMMON)),
    )
    statuses = [_json(outcome) for outcome in crossed]
    report.require(
        "primary/layout/interop",
        all(isinstance(status, dict) and status.get("name") == "alpha" for status in statuses),
        f"an edition could not read the registry the other migrated: {crossed!r}",
    )
    # A name in both layouts, as an older build creating an agent after the move would leave,
    # is refused by both editions and never touched by a migration.
    for root in roots:
        _seed_layout_one(root, ("alpha",))
    conflicted = harness.invoke(case, ("migrate-layout", "--apply", *_COMMON))
    conflict_reports = [_layout_report(outcome, root) for outcome, root in zip(conflicted, roots, strict=True)]
    refused = harness.invoke(case, ("status", "alpha", *_COMMON))
    report.require(
        "primary/layout/conflict",
        all(outcome.returncode == 1 for outcome in conflicted)
        and _paired_agree(conflict_reports[0], conflict_reports[1], harness.same_edition)
        and isinstance(conflict_reports[0], dict)
        and conflict_reports[0].get("conflicts") == ["alpha"]
        and all((root / "registry/alpha/agent.json").is_file()
                and (root / "registry/agents/alpha/agent.json").is_file() for root in roots)
        and all(outcome.returncode != 0 and "both registry layouts" in outcome.stderr for outcome in refused),
        f"a name in both layouts was not refused alike: {conflicted!r} {refused!r}",
    )


_RUST_ONLY_REFUSAL = "is implemented only by the Rust edition of agentctl"
_BOOT_ID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")


def _rust_only(harness: Harness, report: Report, case: PairCase, label: str,
               arguments: Sequence[str]) -> Outcome:
    """Invoke a Rust-only command: the Python edition must refuse it by name with exit
    status 2 and create nothing, and the Rust outcome is returned for frozen checks.

    ``watch``, ``watch-agents`` and ``restore`` have no Python implementation to agree
    with (py/agentctl/cli.py ``_RUST_ONLY``), so this group pins the Rust behaviour
    against frozen expectations instead of forcing parity the contract does not have.
    """
    python, rust = harness.invoke(case, arguments)
    report.require(
        f"{label}/python-refusal",
        python.returncode == 2 and not python.stdout
        and _RUST_ONLY_REFUSAL in python.stderr
        and "traceback" not in python.stderr.lower(),
        f"the Python edition did not refuse a Rust-only command by name: {python!r}",
    )
    return rust


def _seed_restore_config(case: PairCase, document: Mapping[str, object]) -> dict[Path, bytes]:
    """Write the same restore.json into both registries (paths stay per-root)."""
    written: dict[Path, bytes] = {}
    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        registry.mkdir(mode=0o700, parents=True, exist_ok=True)
        registry.chmod(0o700)
        seeded = {
            key: (value.replace("<ROOT>", str(root)) if isinstance(value, str) else value)
            for key, value in document.items()
        }
        payload = json.dumps(seeded, indent=2, sort_keys=True).encode()
        (registry / "restore.json").write_bytes(payload)
        written[root] = payload
    return written


def _watch_services(harness: Harness, report: Report) -> None:
    """`watch` and `watch-agents` are Rust-only: the Python edition refuses them, and
    the Rust edition is pinned against frozen health reports on fixture registries.

    Every pass is `--once --check-only` against the case's fake Herdr with an explicit
    fixture `--state-dir`, so no unit is started, no alert is sent, and no live agent
    or host unit is touched. Configurations name no units or timers for the same
    reason: a configured unit would be judged by the host's real service manager.
    """
    case = harness.case("watch-services")
    for command in ("watch", "watch-agents"):
        python, rust = harness.invoke(case, (command, "--help"))
        report.require(
            f"watch/help/{command}",
            python.returncode == rust.returncode == 0
            and "Rust edition only" in python.stdout
            and "--once" in rust.stdout and "--check-only" in rust.stdout,
            f"help for a Rust-only command diverged: python={python!r} rust={rust!r}",
        )
    rust = _rust_only(harness, report, case, "watch/once",
                      ("watch", "--once", "--check-only", "--state-dir", "<ROOT>/watch-state", *_COMMON))
    health = _json(rust)
    report.require(
        "watch/once/report",
        rust.returncode == 0 and not rust.stderr and isinstance(health, dict)
        and health.get("schema") == "agentctl-watch-health/v1" and health.get("ok") is True
        and health.get("findings") == [{
            "check": "herdr", "subject": "server", "ok": True,
            "detail": "answers", "repair": None,
        }]
        and health.get("notice") == {"sent": False, "reason": "check only"}
        and health.get("warnings") == []
        and isinstance(health.get("boot_id"), str)
        and _BOOT_ID.fullmatch(str(health["boot_id"])) is not None
        and isinstance(health.get("checked_at"), (int, float))
        and not isinstance(health.get("checked_at"), bool),
        f"the Rust watch pass on an empty registry diverged: {rust!r}",
    )
    written = case.rust_root / "watch-state" / "health.json"
    try:
        persisted = json.loads(written.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        persisted = None
    health_findings = health.get("findings") if isinstance(health, dict) else None
    report.require(
        "watch/once/health-file",
        isinstance(persisted, dict) and persisted.get("schema") == "agentctl-watch-health/v1"
        and persisted.get("ok") is True and persisted.get("findings") == health_findings
        and not (case.python_root / "watch-state").exists()
        and not (case.python_root / "registry").exists(),
        "watch --once did not persist its health report, or the refusal wrote state",
    )
    # The same pass under `adv` (#3351 agentctl-cli-slice2), in its own state directory: one
    # adv spelling of a case this group already pins, not a second copy of the group. The
    # findings are the alias run's, since only the name changed.
    rust = _rust_only(harness, report, case, "watch/adv-once",
                      ("adv", "ops", "watch", "--once", "--check-only",
                       "--state-dir", "<ROOT>/watch-adv-state", *_COMMON))
    health = _json(rust)
    report.require(
        "watch/adv-once/report",
        rust.returncode == 0 and not rust.stderr and isinstance(health, dict)
        and health.get("schema") == "agentctl-watch-health/v1" and health.get("ok") is True
        and health.get("findings") == health_findings
        and (case.rust_root / "watch-adv-state" / "health.json").is_file()
        and not (case.python_root / "watch-adv-state").exists(),
        f"the Rust adv watch pass diverged: {rust!r}",
    )
    rust = _rust_only(harness, report, case, "watch/agents-once",
                      ("watch-agents", "--once", "--check-only", "--coordinator", "coord",
                       "--state-dir", "<ROOT>/agent-watch-state", *_COMMON))
    watched = _json(rust)
    report.require(
        "watch/agents-once/report",
        rust.returncode == 0 and isinstance(watched, dict)
        and watched.get("schema") == "agentctl-agent-watch/v1" and watched.get("ok") is True
        and watched.get("agents") == 0 and watched.get("coordinator") == "coord"
        and watched.get("episodes") == [] and watched.get("probe_error") is None
        and watched.get("notice") == {"sent": False, "reason": "check only", "waiting": 0},
        f"the Rust watch-agents pass on an empty registry diverged: {rust!r}",
    )
    report.require(
        "watch/agents-once/state-file",
        (case.rust_root / "agent-watch-state" / "agent-watch.json").is_file()
        and not (case.python_root / "agent-watch-state").exists(),
        "watch-agents --once did not persist its report, or the refusal wrote state",
    )
    configured = harness.case("watch-configured")
    _seed_restore_config(configured, {
        "schema": "agentctl-restore/v1", "coordinator": "coordinator",
        "report_dir": "<ROOT>/restore-reports",
    })
    rust = _rust_only(harness, report, configured, "watch/configured",
                      ("watch", "--once", "--check-only", "--state-dir", "<ROOT>/watch-state", *_COMMON))
    health = _json(rust)
    findings = health.get("findings") if isinstance(health, dict) else None
    report.require(
        "watch/configured/report",
        rust.returncode == 1 and isinstance(findings, list) and len(findings) == 3
        and findings[0] == {
            "check": "herdr", "subject": "server", "ok": True,
            "detail": "answers", "repair": None,
        }
        and isinstance(findings[1], dict)
        and findings[1].get("check") == "restore" and findings[1].get("ok") is False
        # #2070: a missing report fails only for desired agents not proven
        # live, and names them; the configured coordinator is unregistered.
        and findings[1].get("detail")
        == "no completed restore report for this boot; missing: coordinator"
        and findings[1].get("missing_restore_report") is True
        and findings[1].get("repair") is None
        and isinstance(findings[1].get("subject"), str)
        and _BOOT_ID.fullmatch(str(findings[1]["subject"])) is not None
        and isinstance(findings[2], dict)
        and findings[2].get("check") == "coordinator" and findings[2].get("ok") is False
        and findings[2].get("subject") == "coordinator"
        and isinstance(health, dict) and health.get("ok") is False
        and "no completed restore report for this boot; missing: coordinator" in rust.stderr
        and not (configured.python_root / "restore-reports").exists(),
        f"the Rust watch pass on a configured registry diverged: {rust!r}",
    )
    rust = _rust_only(harness, report, case, "watch/invalid-interval",
                      ("watch", "--once", "--interval", "5", *_COMMON))
    report.require(
        "watch/invalid-interval/rust",
        rust.returncode == 2 and "invalid value" in rust.stderr
        and "traceback" not in rust.stderr.lower() and "panicked" not in rust.stderr.lower(),
        f"an out-of-range watch interval was not a clean Rust usage error: {rust!r}",
    )


def _restore_team(harness: Harness, report: Report) -> None:
    """`restore` is Rust-only: the Python edition refuses it, and the Rust edition is
    pinned against frozen restore reports on fixture registries.

    Dry runs and a report-dir-only real run keep every effect inside the case: no
    coordinator is registered, no unit is started (dry runs only name the units a
    real run would start), and slot images name no wrkslots binary.
    """
    case = harness.case("restore-team")
    python, rust = harness.invoke(case, ("restore", "--help"))
    report.require(
        "restore/help",
        python.returncode == rust.returncode == 0
        and "Rust edition only" in python.stdout
        and "--dry-run" in rust.stdout and "--write-agents" in rust.stdout
        and "--migrate-watch-settings" in rust.stdout,
        f"restore help diverged: python={python!r} rust={rust!r}",
    )
    rust = _rust_only(harness, report, case, "restore/dry-run-empty",
                      ("restore", "--dry-run", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/dry-run-empty/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("schema") == "agentctl-restore-report/v1"
        and value.get("dry_run") is True and value.get("complete") is False
        and value.get("would_complete") is True and value.get("refused") == 0
        and value.get("agents") == [] and value.get("units") == []
        and value.get("herdr") == {"ready": True, "waited_seconds": 0.0}
        and value.get("slot_images") == {"action": "skipped", "reason": "dry run"}
        and value.get("certificate") == {"present": None, "detail": "not configured"}
        and value.get("trigger") == "manual"
        and isinstance(value.get("boot_id"), str)
        and _BOOT_ID.fullmatch(str(value["boot_id"])) is not None
        and str(value.get("report", "")).endswith(f"/{value['boot_id']}.json")
        and (case.rust_root / "registry" / ".restore.lock").is_file()
        and not (case.python_root / "registry").exists(),
        f"the Rust restore dry run on an empty registry diverged: {rust!r}",
    )
    # The empty dry run under `adv` (#3351 agentctl-cli-slice2), on a registry of its own so
    # the report is the empty one again: one adv spelling of a case this group already pins,
    # with the same Python refusal by name.
    under = harness.case("restore-adv")
    rust = _rust_only(harness, report, under, "restore/adv-dry-run-empty",
                      ("adv", "recovery", "restore", "--dry-run", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/adv-dry-run-empty/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("schema") == "agentctl-restore-report/v1"
        and value.get("dry_run") is True and value.get("would_complete") is True
        and value.get("refused") == 0 and value.get("agents") == []
        and value.get("units") == [] and value.get("trigger") == "manual"
        and (under.rust_root / "registry" / ".restore.lock").is_file()
        and not (under.python_root / "registry").exists(),
        f"the Rust adv restore dry run diverged: {rust!r}",
    )
    configured = harness.case("restore-configured")
    written = _seed_restore_config(configured, {
        "schema": "agentctl-restore/v1", "coordinator": "coordinator",
        "units": ["example.service"], "report_dir": "<ROOT>/restore-reports",
    })
    rust = _rust_only(harness, report, configured, "restore/dry-run-configured",
                      ("restore", "--dry-run", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/dry-run-configured/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("coordinator") == {
            "name": "coordinator", "action": "refused",
            "reason": "the coordinator is not registered",
        }
        and value.get("units") == [{"unit": "example.service", "action": "start", "dry_run": True}]
        and value.get("would_complete") is False and value.get("complete") is False
        and value.get("report") == f"<ROOT>/restore-reports/{value.get('boot_id')}.json"
        and not (configured.rust_root / "restore-reports").exists()
        and all((root / "registry" / "restore.json").read_bytes() == payload
                for root, payload in written.items()),
        f"the Rust restore dry run on a configured registry diverged: {rust!r}",
    )
    rust = _rust_only(harness, report, configured, "restore/write-agents",
                      ("restore", "--write-agents", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/write-agents/preview",
        rust.returncode == 0 and value == {
            "action": "preview", "coordinator": "coordinator", "before": [], "after": [],
            "added": [], "removed": [], "mismatches": [],
        }
        and all((root / "registry" / "restore.json").read_bytes() == payload
                for root, payload in written.items()),
        f"restore --write-agents preview diverged or wrote: {rust!r}",
    )
    real = harness.case("restore-real")
    _seed_restore_config(real, {
        "schema": "agentctl-restore/v1", "report_dir": "<ROOT>/restore-reports",
    })
    rust = _rust_only(harness, report, real, "restore/real", ("restore", *_COMMON))
    value = _json(rust)
    report_path = real.rust_root / "restore-reports" / f"{value.get('boot_id')}.json" \
        if isinstance(value, dict) else Path()
    try:
        persisted = json.loads(report_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        persisted = None
    report.require(
        "restore/real/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("complete") is True and value.get("dry_run") is False
        and value.get("refused") == 0
        # Multi-project images (#2089): `slot_images` is the restore
        # project's own row, so the #2089 change decorates it with the project
        # path, and the additive `slot_images_by_project` carries the same row.
        # Restore asks each lane's own manager (#3328), so the row names the
        # manager it settled on too -- null here, where nobody configured one.
        and value.get("slot_images") == {
            "action": "skipped",
            "project": "<ROOT>",
            "reason": "no wrkslots configured (PATH is never consulted)",
            "wrkslots": None,
        }
        and value.get("slot_images_by_project") == [value.get("slot_images")]
        and isinstance(persisted, dict) and persisted.get("complete") is True
        and persisted.get("schema") == "agentctl-restore-report/v1"
        and not (real.python_root / "restore-reports").exists()
        and not (real.python_root / "registry" / ".restore.lock").exists(),
        f"the Rust restore on an empty registry diverged: {rust!r}",
    )
    rust = _rust_only(harness, report, real, "restore/already-restored", ("restore", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/already-restored/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("action") == "already-restored"
        and value.get("replayed") is True
        and value.get("complete") is True
        and value.get("refused") == 0
        and value.get("refused_lanes") == []
        and value.get("would_complete") is True
        and value.get("agents") == []
        and value.get("schema") == "agentctl-restore-report/v1"
        and value.get("report") == f"<ROOT>/restore-reports/{value.get('boot_id')}.json",
        f"a second restore for the same boot diverged: {rust!r}",
    )
    # #3071: the warning's command moves the watch keys, and the
    # restore that follows reads them where they now live.
    moving = harness.case("restore-watch-settings")
    seeded = _seed_restore_config(moving, {
        "schema": "agentctl-restore/v1", "report_dir": "<ROOT>/restore-reports",
        "duties": {"tab_hygiene": False}, "herdr_unit": "herdr-server.service",
    })
    rust = _rust_only(harness, report, moving, "restore/watch-settings-preview",
                      ("restore", "--migrate-watch-settings", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/watch-settings-preview/report",
        rust.returncode == 0 and value == {
            "registry": "<ROOT>/registry", "apply": False,
            "source": "<ROOT>/registry/restore.json",
            "destination": "<ROOT>/registry/watch.json", "backup": None,
            "would_move": ["duties", "herdr_unit"], "would_remove_duplicates": [],
        }
        and all((root / "registry" / "restore.json").read_bytes() == payload
                for root, payload in seeded.items())
        and not (moving.rust_root / "registry" / "watch.json").exists()
        and not (moving.rust_root / "registry" / "backups").exists(),
        f"restore --migrate-watch-settings preview diverged or wrote: {rust!r}",
    )
    rust = _rust_only(harness, report, moving, "restore/watch-settings-apply",
                      ("restore", "--migrate-watch-settings", "--apply", *_COMMON))
    value = _json(rust)
    backup = Path(str(value.get("backup")).replace("<ROOT>", str(moving.rust_root))) \
        if isinstance(value, dict) else Path()
    try:
        moved_watch = json.loads(
            (moving.rust_root / "registry" / "watch.json").read_text(encoding="utf-8"))
        trimmed = json.loads(
            (moving.rust_root / "registry" / "restore.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        moved_watch, trimmed = None, None
    report.require(
        "restore/watch-settings-apply/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("apply") is True
        and value.get("moved") == ["duties", "herdr_unit"]
        and value.get("duplicates_removed") == []
        and str(value.get("backup", "")).startswith(
            "<ROOT>/registry/backups/watch-settings-")
        and (backup / "restore.json").read_bytes() == seeded[moving.rust_root]
        and moved_watch == {"schema": "agentctl-watch/v1",
                            "duties": {"tab_hygiene": False},
                            "herdr_unit": "herdr-server.service"}
        and trimmed == {"schema": "agentctl-restore/v1",
                        "report_dir": str(moving.rust_root / "restore-reports")}
        and (moving.python_root / "registry" / "restore.json").read_bytes()
        == seeded[moving.python_root]
        and not (moving.python_root / "registry" / "watch.json").exists(),
        f"restore --migrate-watch-settings --apply diverged: {rust!r}",
    )
    rust = _rust_only(harness, report, moving, "restore/watch-settings-boot",
                      ("restore", *_COMMON))
    value = _json(rust)
    report.require(
        "restore/watch-settings-boot/report",
        rust.returncode == 0 and isinstance(value, dict)
        and value.get("complete") is True
        and isinstance(value.get("tab_hygiene"), dict)
        and value["tab_hygiene"].get("action") == "skipped"
        and value["tab_hygiene"].get("reason") == "tab_hygiene duty off",
        f"a restore ignored the duty watch.json turns off: {rust!r}",
    )
    conflict = harness.case("restore-watch-conflict")
    seeded = _seed_restore_config(conflict, {
        "schema": "agentctl-restore/v1", "herdr_unit": "a.service",
    })
    held = b'{"schema": "agentctl-watch/v1", "herdr_unit": "b.service"}'
    for root in (conflict.python_root, conflict.rust_root):
        (root / "registry" / "watch.json").write_bytes(held)
    rust = _rust_only(harness, report, conflict, "restore/watch-settings-conflict",
                      ("restore", "--migrate-watch-settings", "--apply", *_COMMON))
    report.require(
        "restore/watch-settings-conflict/rust",
        rust.returncode == 75 and not rust.stdout
        and "herdr_unit" in rust.stderr and "differing values" in rust.stderr
        and all((root / "registry" / "restore.json").read_bytes() == payload
                and (root / "registry" / "watch.json").read_bytes() == held
                for root, payload in seeded.items())
        and not (conflict.rust_root / "registry" / "backups").exists(),
        f"differing watch values were not refused whole: {rust!r}",
    )
    invalid = harness.case("restore-invalid-config")
    _seed_restore_config(invalid, {"schema": "nope/v9"})
    rust = _rust_only(harness, report, invalid, "restore/invalid-config",
                      ("restore", "--dry-run", *_COMMON))
    report.require(
        "restore/invalid-config/rust",
        rust.returncode == 75 and not rust.stdout
        and "schema must be agentctl-restore/v1" in rust.stderr,
        f"an invalid restore.json was not refused by the Rust edition: {rust!r}",
    )
    rust = _rust_only(harness, report, invalid, "watch/invalid-config",
                      ("watch", "--once", "--check-only", "--state-dir", "<ROOT>/watch-state", *_COMMON))
    report.require(
        "watch/invalid-config/rust",
        rust.returncode == 75 and not rust.stdout
        and "schema must be agentctl-restore/v1" in rust.stderr,
        f"watch accepted an invalid restore.json: {rust!r}",
    )


def _mcp_invoke(harness: Harness, case: PairCase, payload: str) -> tuple[Outcome, Outcome]:
    """Run both `agentctl mcp` servers on the same stdio payload, in the harness's
    guarded environment (the paired `Harness.invoke` gives editions an empty stdin,
    which an MCP server can only answer with silence)."""
    outcomes: list[Outcome] = []
    for command, root in ((harness.python, case.python_root), (harness.rust, case.rust_root)):
        argv = ["--registry", str(root / "registry"), "--herdr-bin", str(root / "fake-herdr"), "mcp"]
        refusal = harness.refuse_host_cli(root, argv)
        if refusal is not None:
            outcomes.append(_normalize_outcome(Outcome(
                127, "", f"cross harness host CLI guard: refused to run the editions: {refusal}\n",
            ), root))
            continue
        environment = with_case_systemctl(
            with_case_git(without_ambient_executables(dict(os.environ)), root), root)
        existing = environment.get("PYTHONPATH", "")
        local = str(REPO_ROOT / "py")
        environment["PYTHONPATH"] = local if not existing else local + os.pathsep + existing
        environment.update({
            "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "NO_COLOR": "1", "HERDR_WORKSPACE_ID": "w1",
        })
        for harness_name in ("AGENTS", "CODEX", "CLAUDE"):
            environment[f"AGENTCTL_{harness_name}_SKILLS_DIR"] = str(
                root / "skill-homes" / harness_name.lower()
            )
        environment["PATH"] = guarded_path(
            root, str(root / "hostile-bin") if _state(root).get("hostile_path")
            else environment.get("PATH"),
        )
        environment["AGENTCTL_MUSE_BIN"] = str(root / "fake-muse-runtime")
        environment["XDG_CONFIG_HOME"] = str(root / "xdg-config")
        try:
            # Through `run_tolerant` like every paired invoke (#1067
            # cross-differential-load-aware): the budget is spent as CPU
            # progress, not raw wall, and the process group is cleaned
            # up on timeout. It takes a stdin fd rather than `input=`,
            # so the payload rides a temp file rewound to its start.
            with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as stdin_file:
                stdin_file.write(payload)
                stdin_file.seek(0)
                completed = run_tolerant(
                    [*command, *argv], timeout_s=TIMEOUT_SECONDS, cwd=root, env=environment,
                    stdin=stdin_file.fileno(), encoding="utf-8", errors="replace",
                )
            outcome = Outcome(completed.returncode, completed.stdout, completed.stderr)
        except subprocess.TimeoutExpired as error:
            outcome = Outcome(124, _decode_timeout(error.stdout),
                              _decode_timeout(error.stderr) + "\nTIMEOUT\n")
        outcomes.append(_normalize_outcome(outcome, root))
    return outcomes[0], outcomes[1]


def _decode_timeout(value: bytes | str | None) -> str:
    if value is None:
        return ""
    return value.decode("utf-8", errors="replace") if isinstance(value, bytes) else value


def _mcp_replies(outcome: Outcome) -> list[object] | None:
    replies: list[object] = []
    for line in outcome.stdout.splitlines():
        try:
            replies.append(json.loads(line))
        except ValueError:
            return None
    return replies


def _mcp_stdio(harness: Harness, report: Report) -> None:
    """Both editions serve the same MCP stdio protocol (`agentctl mcp`).

    The corpus compares parsed JSON-RPC replies exactly, except the three replies
    whose message wording is each implementation's own (its JSON parser's error, its
    argument-shape sentence, and the operating system's error text): those compare
    the error code, the id, and the shared refusal prefix only.
    """
    case = harness.case("mcp-stdio")
    eof = harness.invoke(case, ("mcp", *_COMMON))
    report.require(
        "mcp/eof",
        all(outcome.returncode == 0 and not outcome.stdout and not outcome.stderr
            for outcome in eof),
        f"an MCP server at end of input was not silent: {eof!r}",
    )
    requests: list[tuple[str, object, str]] = [
        ("initialize", {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                        "params": {"protocolVersion": "2024-11-05"}}, "exact"),
        ("notification", {"jsonrpc": "2.0", "method": "notifications/initialized"}, "none"),
        ("ping", {"jsonrpc": "2.0", "id": "p1", "method": "ping"}, "exact"),
        ("tools-list", {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}, "exact"),
        ("list-empty", {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                        "params": {"name": "agent_list", "arguments": {}}}, "exact"),
        ("missing-required", {"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                              "params": {"name": "agent_status", "arguments": {}}}, "exact"),
        ("unknown-field", {"jsonrpc": "2.0", "id": 5, "method": "tools/call",
                           "params": {"name": "agent_status",
                                      "arguments": {"name": "worker", "bogus": 1}}}, "exact"),
        ("bool-name", {"jsonrpc": "2.0", "id": 6, "method": "tools/call",
                       "params": {"name": "agent_status", "arguments": {"name": True}}}, "exact"),
        ("unknown-tool", {"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                          "params": {"name": "agent_nope", "arguments": {}}}, "exact"),
        ("unsupported-method", {"jsonrpc": "2.0", "id": 8, "method": "bogus/method"}, "exact"),
        ("wrong-version", {"jsonrpc": "1.0", "id": 9, "method": "ping"}, "exact"),
        ("status-absent", {"jsonrpc": "2.0", "id": 10, "method": "tools/call",
                           "params": {"name": "agent_status",
                                      "arguments": {"name": "worker"}}}, "error-text"),
        ("arguments-not-object", {"jsonrpc": "2.0", "id": 11, "method": "tools/call",
                                  "params": {"name": "agent_status",
                                             "arguments": "nope"}}, "code"),
        ("missing-tool-name", {"jsonrpc": "2.0", "id": 12, "method": "tools/call",
                               "params": {"arguments": {}}}, "exact"),
        ("request-not-object", [1, 2], "code"),
        ("invalid-json", "not json", "code"),
    ]
    payload = "".join(
        (request if isinstance(request, str) else json.dumps(request)) + "\n"
        for _label, request, _mode in requests
    )
    python, rust = _mcp_invoke(harness, case, payload)
    python_replies, rust_replies = _mcp_replies(python), _mcp_replies(rust)
    expected = [(label, mode) for label, _request, mode in requests if mode != "none"]
    report.require(
        "mcp/stdio/framing",
        python.returncode == rust.returncode == 0 and not python.stderr and not rust.stderr
        and python_replies is not None and rust_replies is not None
        and len(python_replies) == len(rust_replies) == len(expected),
        f"MCP replies were not one JSON document per request: python={python!r} rust={rust!r}",
    )
    if python_replies is None or rust_replies is None \
            or len(python_replies) != len(expected) or len(rust_replies) != len(expected):
        return
    for (label, mode), python_reply, rust_reply in zip(expected, python_replies, rust_replies, strict=True):
        if mode == "exact":
            report.require(
                f"mcp/stdio/{label}",
                _paired_agree(python_reply, rust_reply, harness.same_edition),
                f"MCP {label} replies diverged: python={python_reply!r} rust={rust_reply!r}",
            )
        elif mode == "error-text":
            texts: list[object] = []
            for reply in (python_reply, rust_reply):
                result = reply.get("result") if isinstance(reply, dict) else None
                content = result.get("content") if isinstance(result, dict) else None
                texts.append(content[0].get("text") if isinstance(content, list) and content
                             and isinstance(content[0], dict) else None)
            report.require(
                f"mcp/stdio/{label}",
                all(isinstance(reply, dict) and isinstance(reply.get("result"), dict)
                    and reply["result"].get("isError") is True for reply in (python_reply, rust_reply))
                and all(isinstance(text, str)
                        and text.startswith("agentctl: cannot inspect agent registry <ROOT>/registry:")
                        for text in texts),
                f"MCP {label} refusals diverged: python={python_reply!r} rust={rust_reply!r}",
            )
        else:
            report.require(
                f"mcp/stdio/{label}",
                all(isinstance(reply, dict) and isinstance(reply.get("error"), dict)
                    and reply["error"].get("code") == -32602
                    and isinstance(reply["error"].get("message"), str)
                    and reply["error"]["message"] != ""
                    for reply in (python_reply, rust_reply))
                and isinstance(python_reply, dict) and isinstance(rust_reply, dict)
                and python_reply.get("id") == rust_reply.get("id"),
                f"MCP {label} error replies diverged: python={python_reply!r} rust={rust_reply!r}",
            )
    live = harness.case("mcp-live")
    if not _start(harness, report, live, "mcp/live/start", "--harness", "codex"):
        return
    payload = "".join(json.dumps(request) + "\n" for request in (
        {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
         "params": {"name": "agent_list", "arguments": {}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
         "params": {"name": "agent_status", "arguments": {"name": "worker"}}},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
         "params": {"name": "agent_send",
                    "arguments": {"name": "worker", "text": "mcp followup",
                                  "message_id": "mcp-1"}}},
    ))
    python, rust = _mcp_invoke(harness, live, payload)
    python_replies, rust_replies = _mcp_replies(python), _mcp_replies(rust)
    contents: list[list[object]] = []
    for replies in (python_replies, rust_replies):
        live_texts: list[object] = []
        for reply in replies or []:
            result = reply.get("result") if isinstance(reply, dict) else None
            content = result.get("content") if isinstance(result, dict) else None
            text = content[0].get("text") if isinstance(content, list) and content \
                and isinstance(content[0], dict) else None
            try:
                live_texts.append(json.loads(text) if isinstance(text, str) else text)
            except ValueError:
                live_texts.append(text)
        contents.append(live_texts)
    report.require(
        "mcp/live/tools",
        python.returncode == rust.returncode == 0
        and python_replies is not None and rust_replies is not None
        and len(python_replies) == len(rust_replies) == 3
        and all(isinstance(reply, dict) and isinstance(reply.get("result"), dict)
                and reply["result"].get("isError") is False
                for reply in (*python_replies, *rust_replies))
        and _paired_agree(contents[0], contents[1], harness.same_edition)
        and isinstance(contents[0][0], list) and len(contents[0][0]) == 1
        and isinstance(contents[0][1], dict) and contents[0][1].get("name") == "worker"
        and all(_submission_count(root, "mcp followup") == 1
                for root in (live.python_root, live.rust_root)),
        f"MCP tools against a live registry diverged: python={python!r} rust={rust!r}",
    )
    _pair(harness, report, live, "mcp/live/stop", ("stop", "worker", *_COMMON))


def _model_override_edition(harness: Harness, report: Report) -> None:
    """`set-model` (#1396) is an intended edition difference: the Rust edition
    records the per-agent model override, and the Python edition refuses it
    by name (`_RUST_ONLY`), exactly as `_rust_only` pins for other Rust-only
    commands. The record field itself is shared: both editions load, keep
    and status-report `model_override` (see the profiles/nested groups)."""
    case = harness.case("model-override")
    rust = _rust_only(harness, report, case, "model-override/set-model",
                      ("set-model", "nobody", "some-model", *_COMMON))
    report.require(
        "model-override/set-model/rust",
        rust.returncode != 0 and "nobody" in (rust.stdout + rust.stderr),
        f"the Rust edition did not refuse set-model for a missing agent: {rust!r}",
    )
    rust = _rust_only(harness, report, case, "model-override/set-model-live",
                      ("set-model", "nobody", "some-model", "--live", *_COMMON))
    report.require(
        "model-override/set-model-live/rust",
        rust.returncode != 0 and "metadata was not updated" in (rust.stdout + rust.stderr),
        f"the Rust edition did not refuse live set-model safely: {rust!r}",
    )


def _replace_edition(harness: Harness, report: Report) -> None:
    """`replace` (#3137) is an intended edition difference: the Rust edition
    reuses a local Herdr pane, and the Python edition refuses it by name
    (`_RUST_ONLY`), exactly as `_rust_only` pins for other Rust-only commands.
    The record's capability list is shared all the same, because it names
    what the record supports rather than what the reporting edition can run,
    so both editions list `replace` for an owned Herdr pane and neither does
    for an adopted one (see the lifecycle and adoption groups)."""
    case = harness.case("replace")
    # Replace inspects the registry before it looks for the agent, unlike
    # set-model, so the registry has to exist for the missing-agent refusal
    # to be the one under test.
    if not _start(harness, report, case, "replace/start"):
        return
    rust = _rust_only(harness, report, case, "replace/dry-run-missing",
                      ("replace", "nobody", "a new task", "--dry-run", *_COMMON))
    report.require(
        "replace/dry-run-missing/rust",
        rust.returncode != 0 and "nobody" in (rust.stdout + rust.stderr),
        f"the Rust edition did not refuse a replace dry run for a missing agent: {rust!r}",
    )


def _custody_dead_lane(harness: Harness, report: Report, label: str) -> PairCase | None:
    """One managed lane in each root, its harness really dead.

    The managed-dead shape alone isn't enough here: `_change` to an
    empty shell leaves the fixture's stand-in process alive, so a
    dry revive skips the lane before any journal fence runs. The
    stand-in therefore dies for real, and its exit is the event
    this waits for, bounded by the shared hang guard.
    """
    case = harness.case(label, {"empty_shell": False})
    if not _start(harness, report, case, label + "/start"):
        return None
    process_ids = [_state(root).get("harness_pid")
                   for root in (case.python_root, case.rust_root)]
    for process_id in process_ids:
        if isinstance(process_id, int):
            try:
                os.kill(process_id, signal.SIGKILL)
            except ProcessLookupError:
                pass
    deadline = time.monotonic() + TIMEOUT_SECONDS
    while (time.monotonic() < deadline
           and any(_fixture_process_alive(process_id) for process_id in process_ids)):
        time.sleep(0.05)
    dead = all(isinstance(process_id, int) and not _fixture_process_alive(process_id)
               for process_id in process_ids)
    report.require(label + "/harness-dead", dead,
                   f"the fixture harnesses didn't die: {process_ids!r}")
    if not dead:
        return None
    _change(case, {"empty_shell": True, "sessionless": True})
    return case


def _plant_exited_switch(root: Path, token: str, ids: list[str], session: str) -> bytes:
    """Plant one `exited` harness-switch journal as the Rust writer
    leaves it, answering with its exact bytes. The document binds
    itself to the token that names its file, so the same journal
    under a former token is a loser and under the record's own
    token the owed switch."""
    directory = root / "registry/.restarts"
    directory.mkdir(mode=0o700, exist_ok=True)
    directory.chmod(0o700)
    payload = json.dumps({
        "schema": "agentctl-restart/v1", "name": "worker", "token": token,
        "session": session, "phase": "exited",
        "discarded_queued_input": [], "stopped_background_items": [],
        "harness_switch": {"from": "codex", "from_session": "codex-session",
                           "harness": "codex", "profile": "codex-fast",
                           "session": session},
        "replace": None, "orphan_custody_unrestored": ids,
    }).encode("utf-8")
    path = directory / f"{token}.json"
    path.write_bytes(payload)
    path.chmod(0o600)
    return payload


def _plant_switch_journal(root: Path, stem: str,
                          document: dict[str, object]) -> bytes:
    directory = root / "registry/.restarts"
    directory.mkdir(mode=0o700, exist_ok=True)
    directory.chmod(0o700)
    payload = json.dumps(document).encode("utf-8")
    path = directory / f"{stem}.json"
    path.write_bytes(payload)
    path.chmod(0o600)
    return payload


def _handoff_pair_document(phase: str, **changes: object) -> dict[str, object]:
    """One switch-and-replace journal starting from
    `former-generation`, as the Rust writer leaves it. The handoff
    copy is this document whole with its phase changed, so a pair
    plants it twice and moves only what later writes may move."""
    document: dict[str, object] = {
        "schema": "agentctl-restart/v1", "name": "worker",
        "token": "former-generation", "session": "switch-session",
        "phase": phase,
        "operation_id": "0123456789abcdef0123456789abcdef",
        "attempt_id": "a" * 32,
        "discarded_queued_input": [], "stopped_background_items": [],
        "harness_switch": {"from": "codex", "from_session": "codex-session",
                           "harness": "codex", "profile": "codex-fast",
                           "session": "switch-session"},
        "replace": {"new_name": "worker-next", "profile": None, "cwd": None,
                    "model": None, "purpose": "the span", "managed_by": None,
                    "takes_reports": False},
        "orphan_custody_unrestored": ["handoff-prompt-1"],
    }
    document.update(changes)
    return document


def _custody_resume_pair(harness: Harness, report: Report) -> None:
    """Resume beside a handoff pair, judged per edition (#3437).

    Resume is a second place a marker-matched copy doesn't fence its
    own operation, beside the switch or replace claim and its plans,
    and Python learned the pair after Rust did: the proof needs two
    documents in hand, never a token lineage. The scenes below
    therefore assert each edition's own outcome and files plainly:
    a proved pair resumes in both, a clone with different terms and
    custody beside the original refuse in both, and an exact second
    handoff splits them, because Rust's cleanup finishes that clone
    prompts-first while Python deletes nothing and keeps its limit
    strict. Pairing the outputs instead would have to normalise
    their tokens before it could say anything, and it would hide
    that last difference rather than pin it.
    """
    def lane(label: str) -> PairCase | None:
        case = harness.case(label)
        if not _start(harness, report, case, label + "/start"):
            return None
        _pair(harness, report, case, label + "/pause",
              ("pause", "worker", *_COMMON))
        for root in (case.python_root, case.rust_root):
            # The published candidate a kill left mid-handoff: the
            # marker names the journal's session, so the copy really
            # is marker-matched, and the lineage holds its starting
            # token.
            path = root / "registry/agents/worker/agent.json"
            document = _record_document(path)
            document["former_tokens"] = ["former-generation"]
            document["harness_switch"] = {
                "from": document.get("harness", "codex"),
                "from_session": "codex-session",
                "session": "switch-session", "profile": "codex-fast",
                "sever_bindings": False,
            }
            path.write_text(json.dumps(document), encoding="utf-8")
        return case

    def plant(case: PairCase, original: dict[str, object],
              copy: dict[str, object]) -> None:
        for root in (case.python_root, case.rust_root):
            token = _record_document(
                root / "registry/agents/worker/agent.json")["token"]
            if not isinstance(token, str):
                raise TypeError("fixture record token must be a string")
            _plant_switch_journal(root, "former-generation", original)
            _plant_switch_journal(root, token, copy)

    def standing(case: PairCase) -> list[tuple[bytes, dict[str, bytes]]]:
        return [((root / "registry/agents/worker/agent.json").read_bytes(),
                 _artifact_bytes(root / "registry/.restarts"))
                for root in (case.python_root, case.rust_root)]

    case = lane("custody-fence/resume-pair")
    if case is not None:
        copy = _handoff_pair_document(
            "handoff", attempt_id="b" * 32, orphan_custody_unrestored=[])
        replace = copy["replace"]
        if isinstance(replace, dict):
            replace["brief_owed"] = True
        plant(case, _handoff_pair_document("exited"), copy)
        journals = [state[1] for state in standing(case)]
        outcomes = harness.invoke(case, ("resume", "worker", *_COMMON))
        for edition, root, outcome, before in zip(
                ("python", "rust"), (case.python_root, case.rust_root),
                outcomes, journals, strict=True):
            document = _parsed(outcome)
            record = _record_document(root / "registry/agents/worker/agent.json")
            report.require(
                f"custody-fence/resume-pair/{edition}-resumes",
                outcome.returncode == 0 and isinstance(document, dict)
                and document.get("name") == "worker"
                and document.get("paused") is False
                and not record.get("paused")
                and isinstance(record.get("harness_switch"), dict)
                and _artifact_bytes(root / "registry/.restarts") == before,
                f"the {edition} edition fenced a proved handoff pair, or "
                f"moved it: {outcome!r} {record!r}")
        # Only the operator's explicit resume earns the exception.
        # Pausing the lane again meets the same pair as a pin, in
        # both editions, and moves nothing.
        paused_before = standing(case)
        outcomes = harness.invoke(case, ("pause", "worker", *_COMMON))
        for edition, outcome in zip(("python", "rust"), outcomes, strict=True):
            report.require(
                f"custody-fence/resume-pair/{edition}-pause-fences",
                outcome.returncode == 1
                and "pending restart journal" in outcome.stderr,
                f"the {edition} edition paused beside a handoff pair: "
                f"{outcome!r}")
        report.require(
            "custody-fence/resume-pair/pause-immutable",
            standing(case) == paused_before,
            "a refused pause moved the record or the pair")

    case = lane("custody-fence/resume-clone")
    if case is None:
        return

    def refuses(label: str) -> None:
        assert case is not None
        before = standing(case)
        outcomes = harness.invoke(case, ("resume", "worker", *_COMMON))
        for edition, root, outcome in zip(
                ("python", "rust"), (case.python_root, case.rust_root),
                outcomes, strict=True):
            record = _record_document(root / "registry/agents/worker/agent.json")
            report.require(
                f"{label}/{edition}-fences",
                outcome.returncode == 1
                and "pending restart journal" in outcome.stderr
                and record.get("paused") is True,
                f"the {edition} edition resumed beside an unproved copy: "
                f"{outcome!r} {record!r}")
        report.require(label + "/immutable", standing(case) == before,
                       "a refused resume moved the record or a journal")

    # One broken check at a time, in the same roots. A same-session
    # original with different replace terms isn't the document the
    # copy was copied from, however well the session matches.
    clone = _handoff_pair_document("exited")
    replace = clone["replace"]
    if isinstance(replace, dict):
        replace["purpose"] = "another span entirely"
    plant(case, clone, _handoff_pair_document("handoff"))
    refuses("custody-fence/resume-clone/different-terms")
    # Custody beside the original is older than the copy by
    # production's own order, so the pair isn't one anyone may write
    # beside until the Rust rerun that owns it settles the set.
    plant(case, _handoff_pair_document("exited"),
          _handoff_pair_document("handoff"))
    for root in (case.python_root, case.rust_root):
        custody = root / "registry/.restarts/custody"
        custody.mkdir(mode=0o700)
        custody.chmod(0o700)
        path = custody / "former-generation.json"
        path.write_text("{}", encoding="utf-8")
        path.chmod(0o600)
    refuses("custody-fence/resume-clone/custody-beside")
    # The exact pair, plus an exact second file at `handoff`, is
    # where the editions split and neither answer is phase alone.
    # Rust resumes, since the clone proves itself whole against the
    # first handoff and cleanup finishes it prompts-first; Python
    # deletes nothing, so its allowance stays exactly one handoff
    # and the clone fences there until a Rust rerun finishes it.
    for root in (case.python_root, case.rust_root):
        (root / "registry/.restarts/custody/former-generation.json").unlink()
        _plant_switch_journal(root, "clone-generation",
                              _handoff_pair_document("handoff"))
    journals = [state[1] for state in standing(case)]
    python_before = standing(case)[0]
    python, rust = harness.invoke(case, ("resume", "worker", *_COMMON))
    report.require(
        "custody-fence/resume-clone/second-handoff/python-fences",
        python.returncode == 1
        and "pending restart journal" in python.stderr
        and _record_document(case.python_root
                             / "registry/agents/worker/agent.json")
        .get("paused") is True
        and standing(case)[0] == python_before,
        f"the Python edition resumed beside a second handoff: {python!r}")
    document = _parsed(rust)
    record = _record_document(case.rust_root / "registry/agents/worker/agent.json")
    report.require(
        "custody-fence/resume-clone/second-handoff/rust-resumes",
        rust.returncode == 0 and isinstance(document, dict)
        and document.get("name") == "worker"
        and document.get("paused") is False
        and not record.get("paused")
        and _artifact_bytes(case.rust_root / "registry/.restarts") == journals[1],
        f"the Rust edition fenced an exact second handoff its cleanup "
        f"finishes, or moved it: {rust!r} {record!r}")


def _custody_fence_edition(harness: Harness, report: Report) -> None:
    """Loser retirement (#3437) is an intended edition difference.

    The Python edition has no token lineage, carry or strict id
    reader, so it retires nothing and names no custody ids; a Rust
    owner route is the remedy, and its refusals say so. Rust fences
    every owed journal all the same, ids named, and retires only a
    strictly proved superseded copy. Dry revive pins both halves
    without a launch: the loser plans a retirement in Rust and
    blocks in Python, an owed `exited` switch blocks both, and
    neither root's files change. Pinning the divergence per edition
    beats normalising it away, since the difference is the contract.
    Resume beside a handoff pair rides the same group and isn't a
    divergence at all, which `_custody_resume_pair` states.
    """
    _custody_resume_pair(harness, report)
    # Python names the exact switch rerun it can't run itself, token
    # included, and only then the conditional retirement: a generic
    # "rerun that restart, switch, or replace" would throw away the
    # profile and token the journal already proved.
    rust_remedy = (
        "rerun `agentctl restart worker --switch-profile codex-fast "
        "--expected-token sha256:")

    def plan(outcome: Outcome) -> dict[str, object]:
        document = _parsed(outcome)
        return document if isinstance(document, dict) else {}

    def immutable(case: PairCase, label: str,
                  before: list[dict[str, bytes]]) -> None:
        roots = (case.python_root, case.rust_root)
        report.require(
            label + "/immutable",
            [_artifact_bytes(root / "registry") for root in roots] == before
            and all(not (root / "registry/.restarts/custody").exists()
                    and not (root / "registry/.revives").exists() for root in roots),
            "a dry revive moved, adopted or journalled something")

    case = _custody_dead_lane(harness, report, "custody-fence/loser")
    if case is not None:
        # A loser by the fence call's terms in both roots, byte for
        # byte: the filename token stands in the record's lineage
        # but outside its current generation, the document binds
        # itself to that token, no marker names its session, and no
        # queue custody stands beside it.
        planted = b""
        for root in (case.python_root, case.rust_root):
            path = root / "registry/agents/worker/agent.json"
            document = _record_document(path)
            document["former_tokens"] = ["former-generation"]
            path.write_text(json.dumps(document), encoding="utf-8")
            planted = _plant_exited_switch(
                root, "former-generation", ["former-switch-prompt-1"],
                "former-session")
        before = [_artifact_bytes(root / "registry")
                  for root in (case.python_root, case.rust_root)]
        python, rust = harness.invoke(
            case, ("revive", "worker", "--dry-run", *_COMMON))
        report.require(
            "custody-fence/loser/python-blocks",
            python.returncode == 0 and plan(python).get("action") == "blocked"
            and rust_remedy in str(plan(python).get("reason"))
            and "if it's a superseded switch or replace copy no operation "
                "can finish, a Rust revive, restart, or switch rerun of "
                "'worker' retires it into `.restarts/custody/retired/` and "
                "reports it, and if it's an exited restart journal whose "
                "lane no longer stands, the Rust edition's `agentctl "
                "doctor` names it and `doctor "
                "--repair-orphan-restart-journals` retires it on the same "
                "terms; this edition won't retire it"
                in str(plan(python).get("reason"))
            and "former-switch-prompt-1" not in python.stdout
            and "orphan_custody_unrestored" not in plan(python)
            and "retired_switch_journals" not in plan(python),
            f"the Python edition judged or retired a former copy: {python!r}")
        # The retired row's paths stand masked, because reports and
        # receipts persist them: each filename becomes the first 12
        # hex digits of its stem's SHA-256, and the quarantine stem
        # is the journal's token beside its bytes' whole digest.
        def masked(stem: str) -> str:
            return "sha256:" + hashlib.sha256(stem.encode()).hexdigest()[:12]

        journal = f"<ROOT>/registry/.restarts/{masked('former-generation')}.json"
        quarantine = (
            "<ROOT>/registry/.restarts/custody/retired/"
            + masked("former-generation." + hashlib.sha256(planted).hexdigest())
            + ".json")
        warnings = plan(rust).get("warnings")
        report.require(
            "custody-fence/loser/rust-plans-retirement",
            rust.returncode == 0 and plan(rust).get("action") == "revive"
            and plan(rust).get("orphan_custody_unrestored")
            == ["former-switch-prompt-1"]
            and plan(rust).get("retired_switch_journals") == [{
                "dry_run": True, "journal": journal,
                "journal_sha256": hashlib.sha256(planted).hexdigest(),
                "operation": "interrupted harness switch", "phase": "exited",
                "quarantine": quarantine,
                "unrestored": ["former-switch-prompt-1"],
            }]
            and isinstance(warnings, list)
            and any(isinstance(warning, str)
                    and "a real run would retire interrupted harness switch "
                        "in its exited phase" in warning
                    for warning in warnings)
            and "former-generation" not in rust.stdout,
            f"the Rust edition didn't plan the retirement whole: {rust!r}")
        immutable(case, "custody-fence/loser", before)

    case = _custody_dead_lane(harness, report, "custody-fence/owed")
    if case is None:
        return
    # The same journal under each record's own token, which is what
    # makes it owed: the switch still owes its launch, slot rebind,
    # handoff notice and cleanup, so no bare route walks past it in
    # either edition. Only the ids and the remedy differ.
    for root in (case.python_root, case.rust_root):
        token = _record_document(root / "registry/agents/worker/agent.json")["token"]
        if not isinstance(token, str):
            raise TypeError("fixture record token must be a string")
        _plant_exited_switch(root, token, ["owed-switch-prompt-1"], "owed-session")
    before = [_artifact_bytes(root / "registry")
              for root in (case.python_root, case.rust_root)]
    python, rust = harness.invoke(case, ("revive", "worker", "--dry-run", *_COMMON))
    report.require(
        "custody-fence/owed/both-block",
        python.returncode == rust.returncode == 0
        and plan(python).get("action") == plan(rust).get("action") == "blocked",
        f"an owed switch didn't block both editions: {python!r} {rust!r}")
    report.require(
        "custody-fence/owed/rust-names-ids",
        plan(rust).get("orphan_custody_unrestored") == ["owed-switch-prompt-1"]
        and "interrupted harness switch in its exited phase"
        in str(plan(rust).get("reason"))
        and "rerun that restart, switch, or replace with the same flags "
            "to finish it first" in str(plan(rust).get("reason"))
        and "retired_switch_journals" not in plan(rust),
        f"the Rust block lost the ids or the rerun: {rust!r}")
    report.require(
        "custody-fence/owed/python-names-rust",
        rust_remedy in str(plan(python).get("reason"))
        and "if it's a superseded switch or replace copy no operation "
            "can finish, a Rust revive, restart, or switch rerun of "
            "'worker' retires it into `.restarts/custody/retired/` and "
            "reports it, and if it's an exited restart journal whose "
            "lane no longer stands, the Rust edition's `agentctl "
            "doctor` names it and `doctor "
            "--repair-orphan-restart-journals` retires it on the same "
            "terms; this edition won't retire it"
            in str(plan(python).get("reason"))
        and "owed-switch-prompt-1" not in python.stdout
        and "orphan_custody_unrestored" not in plan(python)
        and "retired_switch_journals" not in plan(python),
        f"the Python block named ids or lost the Rust remedy: {python!r}")
    immutable(case, "custody-fence/owed", before)


def _raw_slash_edition(harness: Harness, report: Report) -> None:
    """Slash-shaped `send` text and `--raw-slash` (#2838).

    Both editions deliver a plain slash line as attributed text under the
    sender header. `--raw-slash` is an intended edition difference: the
    Python edition refuses it by name with exit status 2 (`_rust_only`),
    and the Rust edition refuses this differential's unproved caller --
    no registered harness ancestor in the fixture registry, and standard
    input is not a terminal, so neither ancestry nor the owner console
    proves anyone -- queueing and typing nothing. The proved paths need
    a registry ancestry fixture and are covered by the Rust unit tests.
    """
    case = harness.case("raw-slash")
    if not _start(harness, report, case, "raw-slash/start"):
        return
    _pair(harness, report, case, "raw-slash/plain-slash",
          ("send", "worker", "/compact", "--message-id", "plain-slash", *_COMMON))
    typed = [_state(root).get("submitted") for root in (case.python_root, case.rust_root)]
    lasts = [value[-1] if isinstance(value, list) and value and isinstance(value[-1], str) else ""
             for value in typed]
    report.require(
        "raw-slash/plain-slash-attributed",
        all(SENDER_HEADER.match(last) and last.endswith("\n/compact") for last in lasts)
        and lasts[0].split("\n", 1)[0] == lasts[1].split("\n", 1)[0],
        f"plain slash text was not delivered attributed alike: {lasts!r}")
    rust = _rust_only(harness, report, case, "raw-slash/raw-slash",
                      ("send", "worker", "/compact", "--raw-slash",
                       "--message-id", "raw-slash-1", *_COMMON))
    report.require(
        "raw-slash/unproved-refused",
        rust.returncode != 0
        and "--raw-slash refused" in (rust.stdout + rust.stderr)
        and "nothing was queued" in (rust.stdout + rust.stderr),
        f"the Rust edition did not refuse an unproved --raw-slash: {rust!r}")
    report.require(
        "raw-slash/nothing-queued-or-typed",
        all(not list((root / "registry/agents/worker/queue").rglob("raw-slash-1.json"))
            and _state(root).get("submitted") == before
            for root, before in zip((case.python_root, case.rust_root), typed, strict=True)),
        "a refused --raw-slash queued or typed something")


def _rename_alias(harness: Harness, report: Report) -> None:
    """`rename --keep-alias`: the old name keeps reaching the same agent (#1777)."""
    common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
    case = harness.case("rename-alias")
    if not _start(harness, report, case, "alias/start", "--harness", "claude"):
        return
    _pair(harness, report, case, "alias/rename", ("rename", "worker", "reviewer", "--keep-alias", "14d", *common))
    report.require("alias/record-written", all(
        (root / "registry" / "aliases" / "worker.json").exists()
        and json.loads((root / "registry" / "aliases" / "worker.json").read_text())["new"] == "reviewer"
        for root in (case.python_root, case.rust_root)), "rename kept no alias record")
    # Commands addressed to the old name reach the renamed agent, with the
    # note on stderr (compared loosely: each edition's expiry minute is its own).
    python, rust = harness.invoke(case, ("status", "worker", *common))
    report.require("alias/status-by-old", python.returncode == rust.returncode == 0
                   and _json_agree(python, rust, harness.same_edition)
                   and isinstance(_json(python), dict)
                   and cast("dict[str, object]", _json(python)).get("name") == "reviewer"
                   and cast("dict[str, object]", cast("dict[str, object]", _json(python)).get("alias", {})).get("old") == "worker"
                   and all("is an alias of 'reviewer'" in outcome.stderr
                           for outcome in (python, rust)),
                   f"status by the old name disagreed: python={python!r} rust={rust!r}")
    python, rust = harness.invoke(case, ("send", "worker", "via the old name", *common))
    report.require("alias/send-by-old", python.returncode == rust.returncode == 0
                   and _json_agree(python, rust, harness.same_edition)
                   and all(_submission_count(root, "via the old name") == 1
                           for root in (case.python_root, case.rust_root)),
                   f"send by the old name disagreed: python={python!r} rust={rust!r}")
    _pair(harness, report, case, "alias/list", ("alias", "list", *common))
    outcomes = harness.invoke(case, ("start", "worker", "--effort", "medium", "--harness", "claude", "--harness-arg=--dangerously-skip-permissions", *common))
    report.require("alias/register-refused", all(
        outcome.returncode != 0 and "alias of 'reviewer'" in outcome.stderr
        for outcome in outcomes), f"registering the old name was not refused: {outcomes!r}")
    _pair(harness, report, case, "alias/rm", ("alias", "rm", "worker", *common))
    outcomes = harness.invoke(case, ("send", "worker", "nobody", *common))
    report.require("alias/removed-is-unknown", all(
        outcome.returncode != 0 and "unknown agent" in outcome.stderr
        for outcome in outcomes), f"the removed alias still resolved: {outcomes!r}")


def _direct_reports(harness: Harness, report: Report) -> None:
    """The direct-report cap and `delegate` (#3015 agentctl-direct-report-cap).

    Both editions refuse the same over-cap start, and a valid Rust
    `delegate --dry-run` is pinned through `_rust_only`, so the Python
    edition refuses it by name. The harness gives each edition its own
    root, so this is not literally one registry: the same synthetic
    registry is cloned identically per edition (a started lead, its
    designation, and eight live reports cloned from the lead's record,
    each carrying a resolved managed_by edge to the lead (#3103
    direct-report-unowned: a lane with neither an edge nor a marker
    counts for nobody), with `sub` granted a real manager role, as
    the ordering group clones its fleet, with no
    settings file, so the default cap applies), and each refusal is
    compared exactly after the harness normalises each root. The
    intended difference is stated in the check rather than
    normalised away: both name parking finished reports before the
    split, and Python adds its root-cost sentence, because it records
    no manager edge and stamps the unowned marker instead. Counting
    corners, successful starts, and the move itself are edition unit
    tests; this group pins only what must agree across editions.
    """
    case = harness.case(
        "direct-reports",
        state={"empty_environment": ["AGENTCTL_CHAT_BRIDGE_INDEX"]})
    outcomes = _pair(harness, report, case, "direct-reports/start-lead", (
        "start", "lead", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "claude", "--model", "chosen-model",
        "--resume", "session-lead",
        "--harness-arg=--dangerously-skip-permissions", *_COMMON))
    if not all(outcome.returncode == 0 for outcome in outcomes):
        return
    reports = ["lane-a", "lane-b", "lane-c", "lane-d",
               "lane-e", "lane-f", "lane-g", "sub"]

    def record(root: Path, name: str) -> dict[str, object]:
        return cast("dict[str, object]", json.loads(
            (root / "registry/agents" / name / "agent.json").read_text(encoding="utf-8")))

    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        template = record(root, "lead")
        for index, name in enumerate(reports):
            cloned = dict(template)
            cloned.update({
                "name": name,
                "token": f"{name}-generation",
                "pane_id": f"w1:p{100 + index}",
                "tab_id": f"w1:t{100 + index}",
                "terminal_id": None,
                "native_session": None,
                "session_agent": None,
                "session_value": None,
            })
            cloned.pop("created_by", None)
            cloned.pop("unowned", None)
            cloned["managed_by"] = {
                "agent": "lead", "registry": os.path.realpath(registry),
                "token": template["token"], "proof": "assigned",
            }
            directory = registry / "agents" / name
            directory.mkdir(mode=0o700)
            (directory / "agent.json").write_text(
                json.dumps(cloned), encoding="utf-8")
            os.chmod(directory / "agent.json", 0o600)
        # The delegate target has to be a real manager already. A
        # target with no role gets its grant in the same command,
        # and that needs grant standing this harness process hasn't
        # got — it isn't a registered caller, and it has no console
        # — so an ungranted `sub` would turn the dry run below into
        # a standing refusal instead of the move it exists to pin.
        _grant_manager(root, "sub")
        (registry / "coordinator.json").write_text(json.dumps({
            "schema": "agentctl-coordinator/v1", "name": "lead",
            "token": record(root, "lead")["token"], "set_at": 0,
        }), encoding="utf-8")
        os.chmod(registry / "coordinator.json", 0o600)
        (root / "delegate-brief.md").write_text(
            "Own the parser lanes and summarise to lead.\n", encoding="utf-8")

    def start_ninth() -> tuple[Outcome, Outcome]:
        return harness.invoke(case, (
            "start", "ninth", "--effort", "medium", "--cwd", "<ROOT>",
            "--workspace-id", "w1", "--harness", "claude",
            "--model", "chosen-model", "--resume", "session-ninth",
            "--harness-arg=--dangerously-skip-permissions", *_COMMON))

    # The guidance both editions print, spelled from the nodes each
    # span holds. No lane in the first span is finished, so the park
    # command keeps its NAME placeholder and no stop command names
    # a live lane as retireable; the finished and overdue spans
    # below name real lanes instead. The harness caller is
    # unproved, which keeps the direct voice on both sides.
    generic_first = (
        "park finished reports first ('agentctl --registry "
        "<ROOT>/registry park NAME --reason "
        "'finished; awaiting retirement' --review-in 2', swapping in "
        "the finished names) or retire them, because finished work "
        "needs no sub-coordinator")

    def split(names: str, spaced: str, first: str = generic_first) -> str:
        return f"{first}; if live work still fills the span, " + (
            "create a sub-coordinator that takes a subset in one start "
            "('agentctl --registry <ROOT>/registry start SUB --cwd DIR "
            "--profile PROFILE --managed-by lead --file BRIEF_FILE "
            f"--takes-reports {names}', choosing SUB, DIR, an existing "
            "PROFILE and a nonempty BRIEF_FILE), or delegate that subset "
            "to an existing live sub-coordinator with room ('agentctl "
            f"--registry <ROOT>/registry delegate --to SUB {spaced} "
            "--brief-file BRIEF_FILE'); the names are a counted subset "
            "that fits, so swap in one area's reports at the same count; "
            "or widen an existing lane (LANE) where its context matches, "
            "rather than adding load to this span, with ('agentctl "
            "--registry <ROOT>/registry set-effort LANE ultra') for a Muse "
            "or Codex lane (Claude Code has no agentctl ultra or ultracode "
            "switch yet, and the change is recorded, not forced mid-turn), "
            "then ('agentctl --registry <ROOT>/registry send LANE --file "
            "LANE_BRIEF_FILE') bundling the related work and telling it to "
            "use its own internal subagents or dynamic workflows and "
            "report one summary")

    def core(guidance: str) -> str:
        return (
            'direct-report cap refused start of "ninth": manager "lead" has 8 '
            "effective direct reports (lane-a, lane-b, lane-c, lane-d, lane-e, "
            "lane-f, lane-g, sub); this start would make 9, over "
            "direct_report_cap 8 in <ROOT>/registry/settings.json. Split the "
            f"span: {guidance}. "
            "Retire a report "
            "that is no longer needed ('agentctl --registry "
            "<ROOT>/registry stop lane-a', or another name above), or "
            "deliberately change direct_report_cap in "
            "<ROOT>/registry/settings.json")

    python_cost = (
        "Python records no manager edge, so this start counts at the "
        "designated coordinator; a manager is recorded with the Rust "
        "'agentctl --registry <ROOT>/registry manage ninth --by MANAGER'. "
        "A lane Python does create carries the deliberate-unowned "
        "marker, so it keeps counting at the designated coordinator "
        "until a manager is recorded or it is parked.")
    python, rust = start_ninth()
    report.require(
        "direct-reports/over-cap-start",
        python.returncode == rust.returncode == 1
        and not python.stdout and not rust.stdout
        and core(split("lane-a,lane-b", "lane-a lane-b")) in python.stderr
        and core(split("lane-a,lane-b", "lane-a lane-b")) in rust.stderr
        and python_cost in python.stderr and python_cost not in rust.stderr
        and all("idle" not in outcome.stderr for outcome in (python, rust))
        and all(not (root / "registry/agents/ninth").exists()
                for root in (case.python_root, case.rust_root)),
        f"the editions did not refuse the same over-cap start: "
        f"python={python!r} rust={rust!r}")

    def snapshot(root: Path) -> dict[str, bytes]:
        registry = root / "registry"
        return {str(path.relative_to(registry)): path.read_bytes()
                for path in sorted(registry.rglob("*")) if path.is_file()}

    before = {root: snapshot(root)
              for root in (case.python_root, case.rust_root)}
    rust = _rust_only(
        harness, report, case, "direct-reports/delegate-dry-run",
        ("delegate", "--to", "sub", "lane-a", "lane-b",
         "--brief-file", "<ROOT>/delegate-brief.md", "--dry-run", *_COMMON))
    document = _json(rust)
    # The warning before the cap carries the same fitted split,
    # parking first, named from what the source still counts after
    # the move.
    warning = ('direct reports: manager "lead" now has 6 effective direct '
               "reports (direct_report_cap 8); plan a sub-coordinator split "
               "before the cap forces one: "
               f"{split('lane-c,lane-d', 'lane-c lane-d')}")
    roster = document.get("roster") if isinstance(document, dict) else None
    report.require(
        "direct-reports/delegate-dry-run/report",
        rust.returncode == 0 and warning in rust.stderr
        and isinstance(document, dict)
        and document.get("dry_run") is True
        and document.get("to") == "sub" and document.get("source") == "lead"
        and document.get("reports") == ["lane-a", "lane-b"]
        and document.get("moving") == ["lane-a", "lane-b"]
        and document.get("moved") == [] and document.get("already") == []
        and document.get("counts") == {
            "source": {"name": "lead", "before": 8, "after": 6},
            "target": {"name": "sub", "before": 0, "after": 2},
        }
        and document.get("direct_report_cap") == 8
        and isinstance(roster, list)
        and [row.get("name") for row in roster if isinstance(row, dict)]
        == ["lane-a", "lane-b"]
        and all(isinstance(row, dict) and row.get("lifecycle") == "running"
                and row.get("slot") is None
                and isinstance(row.get("directory"), str) and row["directory"]
                and set(row) == {"name", "purpose", "lifecycle", "slot", "directory"}
                for row in roster)
        and isinstance(document.get("message_id"), str)
        and re.fullmatch(r"delegate-[0-9a-f]{64}",
                         str(document["message_id"])) is not None
        and document.get("manager_grant") == {
            "created": False,
            "grant_id": hashlib.sha256(b"sub").hexdigest()[:32]}
        and document.get("message") is None
        and document.get("warnings") == [warning],
        f"the Rust delegate dry run diverged: {rust!r}")
    report.require(
        "direct-reports/delegate-dry-run/writes-nothing",
        all(snapshot(root) == before[root]
            for root in (case.python_root, case.rust_root)),
        "a delegate dry run, or the Python refusal, wrote registry state")

    # The same span with finished lanes standing in it, so both
    # editions' park-first guidance is compared naming real lanes:
    # the finished pair leads the park command, one of them carries
    # the stop command, and the split subset comes only from lanes
    # that can still move. Python's marker sentence is the one
    # intended difference, exactly as in the plain span above.
    def stamp(name: str, **changes: object) -> None:
        for root in (case.python_root, case.rust_root):
            path = root / "registry/agents" / name / "agent.json"
            document = _record_document(path)
            for key, value in changes.items():
                if value is None:
                    document.pop(key, None)
                else:
                    document[key] = value
            path.write_text(json.dumps(document), encoding="utf-8")
            os.chmod(path, 0o600)

    for name in ("lane-c", "lane-d"):
        stamp(name, finished={"schema": "agentctl-finished/v1",
                              "kind": "done", "since": 1.0,
                              "verdict": f"DONE: {name}"})
    finished_first = (
        "park finished reports first (lane-c, lane-d) with 'agentctl "
        "--registry <ROOT>/registry park lane-c lane-d --reason "
        "'finished; awaiting retirement' --review-in 2' or retire "
        "them ('agentctl --registry <ROOT>/registry stop lane-c'), "
        "because finished work needs no sub-coordinator")
    python, rust = start_ninth()
    report.require(
        "direct-reports/over-cap-finished",
        python.returncode == rust.returncode == 1
        and core(split("lane-a,lane-b", "lane-a lane-b", finished_first))
        in python.stderr
        and core(split("lane-a,lane-b", "lane-a lane-b", finished_first))
        in rust.stderr
        and python_cost in python.stderr and python_cost not in rust.stderr
        and all("park NAME" not in outcome.stderr
                for outcome in (python, rust)),
        f"finished lanes weren't named alike: python={python!r} rust={rust!r}")
    # A root full of overdue parks gets the re-park that relieves
    # it, and neither edition prints a subset delegate and
    # --takes-reports would both refuse by name.
    every = "lane-a lane-b lane-c lane-d lane-e lane-f lane-g sub"
    for name in every.split():
        stamp(name, finished=None, managed_by=None, parked={
            "schema": "agentctl-parked/v1", "parked_at": 1.0,
            "review_at": 2.0, "reason": "waiting on a review",
            "parked_by": {"kind": "owner-console", "user": "owner"}})
    overdue = (
        "park the overdue parked lanes again (lane-a, lane-b, lane-c, "
        "lane-d, lane-e, lane-f, lane-g, sub) with 'agentctl "
        f"--registry <ROOT>/registry park {every} --reason "
        "'finished; awaiting retirement' --review-in 2', or retire "
        "them, because an overdue park counts until somebody looks "
        "at it and no delegate or split start may take a parked "
        "lane; no counted report can move yet, so no delegate or "
        "split start is printed here")
    python, rust = start_ninth()
    report.require(
        "direct-reports/over-cap-overdue-parks",
        python.returncode == rust.returncode == 1
        and core(overdue) in python.stderr and core(overdue) in rust.stderr
        and python_cost in python.stderr and python_cost not in rust.stderr
        and all("--takes-reports" not in outcome.stderr
                and "delegate --to" not in outcome.stderr
                for outcome in (python, rust)),
        f"overdue parks weren't judged alike: python={python!r} rust={rust!r}")

    # #3129: a tree materially wider than the counted span warns in
    # both editions, and the start still succeeds because the lanes
    # already standing carry neither an edge the tree resolves nor a
    # deliberate-unowned marker. The counts are the intended
    # difference: `own` carries Python's marker and counts on one
    # side, while an unproved Rust caller chose nothing, so its lane
    # stays free-floating. The Rust audit of the
    # stranded set is pinned through `_rust_only` beside it.
    case = harness.case(
        "direct-reports-tree",
        state={"empty_environment": ["AGENTCTL_CHAT_BRIDGE_INDEX"]})
    outcomes = _pair(harness, report, case, "direct-reports/tree/start-lead", (
        "start", "lead", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "claude", "--model", "chosen-model",
        "--resume", "session-lead",
        "--harness-arg=--dangerously-skip-permissions", *_COMMON))
    if not all(outcome.returncode == 0 for outcome in outcomes):
        return
    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        template = record(root, "lead")
        # The fixture holds one live pane, so the lead moves to a
        # synthetic one and the start below can take the fixture's.
        lead_path = registry / "agents" / "lead" / "agent.json"
        lead = dict(template, pane_id="w1:p900", tab_id="w1:t900",
                    terminal_id=None)
        lead_path.write_text(json.dumps(lead), encoding="utf-8")
        for index, (name, edge_registry, token) in enumerate([
                ("lane-a", os.path.realpath(registry), "lead-earlier"),
                ("lane-b", os.path.realpath(registry), "lead-earlier"),
                ("foreign", "/other/registry", str(template["token"]))]):
            cloned = dict(template)
            cloned.update({
                "name": name,
                "token": f"{name}-generation",
                "pane_id": f"w1:p{200 + index}",
                "tab_id": f"w1:t{200 + index}",
                "terminal_id": None,
                "native_session": None,
                "session_agent": None,
                "session_value": None,
            })
            cloned.pop("created_by", None)
            cloned.pop("unowned", None)
            cloned["managed_by"] = {
                "agent": "lead", "registry": edge_registry,
                "token": token, "proof": "assigned",
            }
            directory = registry / "agents" / name
            directory.mkdir(mode=0o700)
            (directory / "agent.json").write_text(
                json.dumps(cloned), encoding="utf-8")
            os.chmod(directory / "agent.json", 0o600)
        (registry / "coordinator.json").write_text(json.dumps({
            "schema": "agentctl-coordinator/v1", "name": "lead",
            "token": record(root, "lead")["token"], "set_at": 0,
        }), encoding="utf-8")
        os.chmod(registry / "coordinator.json", 0o600)
    # Not `_pair`: the warnings below are meant to differ, so exact
    # stderr and JSON agreement isn't the claim this start makes.
    python, rust = harness.invoke(case, _with_effort((
        "start", "own", "--effort", "medium", "--cwd", "<ROOT>",
        "--workspace-id", "w1", "--harness", "claude",
        "--model", "chosen-model", "--resume", "session-own",
        "--harness-arg=--dangerously-skip-permissions", *_COMMON)))
    report.require(
        "direct-reports/tree/start",
        python.returncode == rust.returncode == 0
        and all(isinstance(_json(outcome), dict)
                and cast("dict[str, object]", _json(outcome)).get("name") == "own"
                for outcome in (python, rust)),
        f"the tree start didn't succeed in both editions: python={python!r} rust={rust!r}")
    tree_warning = (
        'direct reports: manager "lead" has 4 live tree children, but '
        "the cap counts only 0 direct reports; 4 lanes hang "
        "there in the tree without counting (foreign, lane-a, lane-b, "
        "own), because free-floating, stale-token, other-registry and unexpired-parked lanes "
        "count for nobody and the cap will not refuse for them. Record "
        "a manager for lanes this team owns ('agentctl --registry "
        "<ROOT>/registry manage NAME --by MANAGER'); 2 of them name "
        "this coordinator and this registry with a stale token "
        "(lane-a, lane-b), and 'agentctl --registry <ROOT>/registry "
        "coordinator repair-reports' audits that stranded set without "
        "writing, while 'agentctl --registry <ROOT>/registry "
        "coordinator repair-reports --apply' rewires it to the "
        "designated coordinator")
    python_tree_warning = tree_warning.replace(
        "the cap counts only 0 direct reports; 4 lanes hang "
        "there in the tree without counting (foreign, lane-a, lane-b, "
        "own)",
        "the cap counts only 1 direct reports; 3 lanes hang "
        "there in the tree without counting (foreign, lane-a, lane-b)")
    assert python_tree_warning != tree_warning
    report.require(
        "direct-reports/tree/warning",
        python_tree_warning in python.stderr and tree_warning in rust.stderr,
        f"the tree warning diverged: python={python!r} rust={rust!r}")
    # A departing stranded lane is pinned, so the audit names it in
    # `skipped` with its warning leading, and only the free lane
    # would move. Python has no repair shape to mirror — the whole
    # coordinator command is Rust-only — so `_rust_only` pins its
    # refusal beside the Rust document.
    def departing_marker(root: Path) -> Path:
        departures = root / "registry/departures"
        departures.mkdir(mode=0o700, exist_ok=True)
        nonce = "a" * 32
        path = departures / f"{nonce}.json"
        path.write_text(json.dumps({
            "schema": "agentctl-departure/v1", "nonce": nonce,
            "agent": "lane-b", "token": "lane-b-generation",
            "began_at": 1.0}), encoding="utf-8")
        os.chmod(path, 0o600)
        return path

    marker = departing_marker(case.rust_root)
    rust = _rust_only(
        harness, report, case, "direct-reports/repair-audit-pinned",
        ("coordinator", "repair-reports", *_COMMON))
    document = _json(rust)
    pinned_warning = (
        'direct reports: "lane-b" is departing, so it wasn\'t '
        "rewritten; a stop route owns its record, and the lane can "
        "move once the departure settles")
    report.require(
        "direct-reports/repair-audit-pinned/report",
        rust.returncode == 0 and isinstance(document, dict)
        and document.get("would_rewire") == ["lane-a"]
        and document.get("skipped") == ["lane-b"]
        and document.get("failed") == []
        and document.get("counts") == {
            "counted_before": 0, "counted_after": 1,
            "tree_children_before": 4, "tree_children_after": 4,
        }
        and isinstance(document.get("warnings"), list)
        and document["warnings"][:1] == [pinned_warning],
        f"a pinned stranded lane wasn't skipped by name: {rust!r}")
    marker.unlink()
    before = {root: snapshot(root)
              for root in (case.python_root, case.rust_root)}
    rust = _rust_only(
        harness, report, case, "direct-reports/repair-audit",
        ("coordinator", "repair-reports", *_COMMON))
    document = _json(rust)
    report.require(
        "direct-reports/repair-audit/report",
        rust.returncode == 0 and isinstance(document, dict)
        and document.get("schema") == "agentctl-coordinator-repair-reports/v1"
        and document.get("apply") is False
        and document.get("from") == "lead"
        and document.get("would_rewire") == ["lane-a", "lane-b"]
        and document.get("skipped") == []
        and document.get("would_clear_coordinator_edge") is False
        and "rewired" not in document
        and document.get("failed") == []
        and document.get("counts") == {
            "counted_before": 0, "counted_after": 2,
            "tree_children_before": 4, "tree_children_after": 4,
        }
        and str(document.get("repair_command", "")).endswith(
            "coordinator repair-reports --apply"),
        f"the Rust repair audit diverged: {rust!r}")
    report.require(
        "direct-reports/repair-audit/writes-nothing",
        all(snapshot(root) == before[root]
            for root in (case.python_root, case.rust_root)),
        "a repair audit, or the Python refusal, wrote registry state")
    # The failed-write half through the real CLI (#3129 review): a
    # lane directory that cannot be written is named in `failed`,
    # the rest still move, exit 1 says so, and a repeat finishes it.
    lane_b = case.rust_root / "registry/agents/lane-b"
    os.chmod(lane_b, 0o500)
    try:
        rust = _rust_only(
            harness, report, case, "direct-reports/repair-failed",
            ("coordinator", "repair-reports", "--apply", *_COMMON))
    finally:
        os.chmod(lane_b, 0o700)
    document = _json(rust)
    failed = document.get("failed") if isinstance(document, dict) else None
    report.require(
        "direct-reports/repair-failed/report",
        rust.returncode == 1 and isinstance(document, dict)
        and document.get("rewired") == ["lane-a"]
        and document.get("skipped") == []
        and document.get("coordinator_edge_cleared") is False
        and isinstance(failed, list) and len(failed) == 1
        and isinstance(failed[0], dict) and failed[0].get("name") == "lane-b"
        and bool(failed[0].get("error")),
        f"a failed repair write did not exit 1 naming the lane: {rust!r}")
    rust = _rust_only(
        harness, report, case, "direct-reports/repair-repeat",
        ("coordinator", "repair-reports", "--apply", *_COMMON))
    document = _json(rust)
    report.require(
        "direct-reports/repair-repeat/report",
        rust.returncode == 0 and isinstance(document, dict)
        and document.get("rewired") == ["lane-b"]
        and document.get("skipped") == []
        and document.get("failed") == [],
        f"repeating the repair did not finish it: {rust!r}")
    # Coordinator set carries the same pins in
    # `direct_reports.skipped`: the departing lane keeps its old
    # edge while the free report rewires to the new root, and the
    # pin warning leads the set's warnings.
    departing_marker(case.rust_root)
    rust = _rust_only(
        harness, report, case, "direct-reports/coordinator-set-pinned",
        ("coordinator", "set", "own", *_COMMON))
    document = _json(rust)
    report.require(
        "direct-reports/coordinator-set-pinned/report",
        rust.returncode == 0 and isinstance(document, dict)
        and document.get("direct_reports") == {
            "previous": "lead", "rewired": ["lane-a"],
            "skipped": ["lane-b"], "coordinator_edge_cleared": False,
        }
        and isinstance(document.get("direct_report_warnings"), list)
        and document["direct_report_warnings"][:1] == [pinned_warning],
        f"coordinator set didn't skip the pinned lane by name: {rust!r}")


def _org(harness: Harness, report: Report) -> None:
    """`org move --dry-run` and the speaker list (#3135).

    Org is Rust-only, so this pins the Rust dry run through
    `_rust_only` and proves neither side wrote: the Python refusal
    happens before parsing, and the dry run takes no locks. The
    synthetic registry is cloned per edition as the direct-reports
    group clones its fleet, with a granted lieutenant holding a
    lane and an unmanaged lane the tree only hangs under the lead,
    because that lane is the whole point: a root move claims
    nobody it can't prove, so the unmanaged lane displays under
    whichever root stands and no pin touches its record. A speaker
    grant would write only the Rust root, so unit tests own it.
    """
    case = harness.case(
        "org", state={"empty_environment": ["AGENTCTL_CHAT_BRIDGE_INDEX"]})
    outcomes = _pair(harness, report, case, "org/start-lead", (
        "start", "lead", "--cwd", "<ROOT>", "--workspace-id", "w1",
        "--harness", "claude", "--model", "chosen-model",
        "--resume", "session-lead",
        "--harness-arg=--dangerously-skip-permissions", *_COMMON))
    if not all(outcome.returncode == 0 for outcome in outcomes):
        return

    def record(root: Path, name: str) -> dict[str, object]:
        return cast("dict[str, object]", json.loads(
            (root / "registry/agents" / name / "agent.json").read_text(encoding="utf-8")))

    for root in (case.python_root, case.rust_root):
        registry = root / "registry"
        template = record(root, "lead")
        tokens = {"lead": template["token"]}
        for index, (name, manager) in enumerate((
                ("lieutenant", "lead"), ("lane", "lieutenant"),
                ("unmanaged", None))):
            cloned = dict(template)
            tokens[name] = f"{name}-generation"
            cloned.update({
                "name": name, "token": tokens[name],
                "pane_id": f"w1:p{200 + index}", "tab_id": f"w1:t{200 + index}",
                "terminal_id": None, "native_session": None,
                "session_agent": None, "session_value": None,
            })
            cloned.pop("created_by", None)
            cloned.pop("unowned", None)
            if manager is None:
                cloned.pop("managed_by", None)
            else:
                cloned["managed_by"] = {
                    "agent": manager, "registry": os.path.realpath(registry),
                    "token": tokens[manager], "proof": "assigned",
                }
            directory = registry / "agents" / name
            directory.mkdir(mode=0o700)
            (directory / "agent.json").write_text(json.dumps(cloned), encoding="utf-8")
            os.chmod(directory / "agent.json", 0o600)
        # Ungranted, the lieutenant would hold nothing and `lane`
        # would roll up to the lead on both sides of the move, so
        # the before tree wouldn't show the span the move keeps.
        _grant_manager(root, "lieutenant")
        (registry / "coordinator.json").write_text(json.dumps({
            "schema": "agentctl-coordinator/v1", "name": "lead",
            "token": tokens["lead"], "set_at": 0,
        }), encoding="utf-8")
        os.chmod(registry / "coordinator.json", 0o600)

    def snapshot(root: Path) -> dict[str, bytes | None]:
        registry = root / "registry"
        return {str(path.relative_to(registry)):
                path.read_bytes() if path.is_file() else None
                for path in sorted(registry.rglob("*"))}

    before = {root: snapshot(root) for root in (case.python_root, case.rust_root)}
    rust = _rust_only(
        harness, report, case, "org/root-dry-run",
        ("org", "move", "--root", "lieutenant", "--dry-run", "--json", *_COMMON))
    document = _json(rust)
    held = cast("dict[str, object]", document) if isinstance(document, dict) else {}

    def part(source: dict[str, object], name: str) -> dict[str, object]:
        value = source.get(name)
        return cast("dict[str, object]", value) if isinstance(value, dict) else {}

    writes = held.get("writes")
    warnings = held.get("warnings")
    report.require(
        "org/root-dry-run/report",
        rust.returncode == 0 and isinstance(document, dict)
        and held.get("schema") == "agentctl-org-move/v1"
        and held.get("dry_run") is True
        and held.get("operation") == "root"
        and held.get("root") == "lieutenant"
        and held.get("previous_coordinator") == "lead"
        and part(held, "before").get("parents") == {
            "lane": "lieutenant", "lead": None,
            "lieutenant": "lead", "unmanaged": "lead"}
        and part(held, "after").get("parents") == {
            "lane": "lieutenant", "lead": "lieutenant",
            "lieutenant": None, "unmanaged": "lieutenant"}
        and part(part(held, "designation"), "before").get("name") == "lead"
        and part(part(held, "designation"), "after").get("name") == "lieutenant"
        and isinstance(writes, list)
        # Detach the root, put the previous coordinator under it with
        # the grant its designation proved, designate. There's no
        # pin for `unmanaged`, because looking like the lead's
        # report never proved it was one.
        and [(row.get("kind"), row.get("agent"), row.get("reason"))
             for row in writes if isinstance(row, dict)] == [
            ("subject", "lieutenant", "requested-root"),
            ("subject", "lead", "previous-coordinator"),
            ("manager-grant", "lead", "previous-coordinator"),
            ("designation", "lieutenant", "requested-root")]
        and part(held, "read_back").get("checked") is False
        and isinstance(warnings, list)
        and any("chat bridges" in str(warning) for warning in warnings)
        and part(part(held, "after"), "tree").get("coordinator") == "lieutenant",
        f"the Rust org dry run diverged: {rust!r}")
    rust = _rust_only(
        harness, report, case, "org/under-dry-run-text",
        ("org", "move", "lane", "--under", "lead", "--dry-run", *_COMMON))
    report.require(
        "org/under-dry-run-text/report",
        rust.returncode == 0 and "Before" in rust.stdout
        and "After" in rust.stdout and "Nothing was written" in rust.stdout,
        f"the Rust org text dry run diverged: {rust!r}")
    rust = _rust_only(
        harness, report, case, "org/speaker-list",
        ("org", "speaker", "list", *_COMMON))
    document = _json(rust)
    report.require(
        "org/speaker-list/report",
        rust.returncode == 0 and isinstance(document, dict)
        and document.get("schema") == "agentctl-team-speakers/v1"
        and document.get("coordinator") == {"name": "lead"}
        and document.get("speakers") == []
        and "generation" not in rust.stdout,
        f"the Rust speaker list diverged: {rust!r}")
    report.require(
        "org/writes-nothing",
        all(snapshot(root) == before[root]
            for root in (case.python_root, case.rust_root)),
        "an org dry run, the speaker list, or the Python refusal wrote registry state")


def _groups() -> list[tuple[str, object]]:
    # Imported here: the group's module imports this one's helpers.
    from agentctl_nested_records import nested_records

    # Revive first, on purpose. It's the group a coordination change
    # breaks soonest — a debt written at the journal unlink, an
    # edge rejudged after it, a record neither edition wrote alone —
    # and it used to sit two thirds of the way down this list, so a
    # slice that never ran the differential learned about it last.
    # The shards interleave, so first here also means first in the
    # shard that carries it.
    return [
        ("revive", _revive_interop),
        ("orientation", _orientation), ("ordering", _ordering), ("lifecycle", _lifecycle),
        ("conversations", _conversations), ("launch-specs", _launch_specs),
        ("profiles", _profiles), ("profile-resume", _profile_resume),
        ("workspace-policy", _workspace_policy), ("skill-install", _skill_install),
        ("profile-refusals", _profile_refusals),
        ("herdr-093", _herdr_093_compatibility), ("muse-adoption", _muse_adoption),
        ("muse14-status", _muse14_status), ("muse-busy", _muse_busy_followup),
        ("handoff", _handoff_and_pending), ("queue-lanes", _queue_lanes),
        ("queue-supersede", _queue_supersede),
        ("registry-interop", _registry_and_interop),
        ("legacy-registry", _legacy_adopted_registry_and_queue),
        ("registry-migration", _registry_layout_migration),
        ("ownership", _ownership), ("dead-retirement", _dead_adopted_retirement),
        ("dead-recovery", _managed_dead_recovery),
        ("stop-recovery", _stop_recovery_quoted_globals),
        ("adoption", _adoption),
        ("identity", _identity_and_rename), ("rename-alias", _rename_alias), ("nested-records", nested_records),
        ("invalid-cli", _invalid_cli), ("watch", _watch_services),
        ("model-override", _model_override_edition),
        ("raw-slash", _raw_slash_edition), ("direct-reports", _direct_reports), ("org", _org),
        ("restore", _restore_team), ("mcp", _mcp_stdio),
        ("replace", _replace_edition), ("custody-fence", _custody_fence_edition),
    ]


def shard_groups(shard: int, shards: int) -> list[tuple[str, object]]:
    """Interleaved shard `shard` of `shards` over the group list (all if shards=1)."""
    groups = _groups()
    if not 0 <= shard < shards:
        raise ValueError(f"shard {shard}/{shards} out of range")
    return groups[shard::shards]


def build_report(
    python_command: Sequence[str], rust_command: Sequence[str],
    *, shard: int = 0, shards: int = 1,
) -> Report:
    """Compare the canonical interface through independent executable clients."""
    report = Report()
    cleaned = _signal_cleaned_tempdir("agentctl-cross-")
    with cleaned as temporary:
        harness = Harness(temporary, python_command, rust_command)
        try:
            for _name, run_group in shard_groups(shard, shards):
                run_group(harness, report)  # type: ignore[operator]
            harness.require_no_host_cli(report)
        finally:
            harness.close()
        if report.failures:
            cleaned.fail()
    return report


def compare_agentctl(
    python_command: Sequence[str], rust_command: Sequence[str],
    *, shard: int = 0, shards: int = 1,
) -> int:
    """Report semantic differences and return a conventional process exit code."""
    report = build_report(python_command, rust_command, shard=shard, shards=shards)
    for failure in report.failures:
        print(f"DIVERGENCE [{failure}]")
    if report.failures:
        print(f"cross[agentctl]: {len(report.failures)} divergence(s) out of {report.checks} paired checks")
        return 1
    print(f"cross[agentctl]: OK - {report.checks} paired checks agree")
    return 0
