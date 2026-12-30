#!/usr/bin/env python3
"""Black-box Python/Rust differential for :command:`herdr-agent`.

Each implementation talks to an isolated executable protocol fixture through its production
client path. The fixture models pane identity, stable sessions, native readiness events, atomic
submission, transcript reads, busy targets, and ambiguous transport failure. The harness also
compares durable queue transitions and crash-sensitive machine outcomes.
"""

from __future__ import annotations

import json
import hashlib
import os
import shlex
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import cast

REPO_ROOT = Path(__file__).resolve().parent.parent
#: Hang guard for one paired invocation, in seconds. This is not a budget
#: a verdict is judged against: an invocation that finishes at any speed
#: passes, and only an invocation that stops making progress for this
#: long, burns twice this much CPU, or runs four times this long in wall
#: time is reported as hung (cross-differentials-robust). The value is in
#: minutes so a runnable edition starved on a host above 75% CPU is never
#: mistaken for a hang.
TIMEOUT_SECONDS = 300


def _tree_cpu_seconds(pid: int) -> float | None:
    """User+system CPU seconds of `pid` and its descendants, or None if gone.

    The direct child often waits on its own children (a fixture shell, git),
    so only the whole tree's CPU shows whether the call is making progress.
    Each process contributes its own utime+stime plus the cutime+cstime of
    children it has already waited for: a short-lived grandchild (one fake
    Herdr spawn) otherwise vanishes from the live tree between polls and its
    CPU — real progress — would read as idleness (#1067
    cross-differential-load-aware). A live child's CPU is not yet in its
    parent's waited-for total, so nothing is counted twice.
    """
    ticks_per_second = os.sysconf("SC_CLK_TCK")
    parents: dict[int, int] = {}
    cpu_ticks: dict[int, int] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text(encoding="utf-8")
        except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
            continue
        close = stat.rfind(")")
        if close < 0:
            continue
        fields = stat[close + 2:].split()
        try:
            child_pid = int(entry.name)
            parents[child_pid] = int(fields[1])  # ppid after comm/state
            # utime + stime + cutime + cstime (waited-for children included).
            cpu_ticks[child_pid] = (
                int(fields[11]) + int(fields[12]) + int(fields[13]) + int(fields[14])
            )
        except (IndexError, ValueError):
            continue
    if pid not in cpu_ticks:
        return None
    children: dict[int, list[int]] = {}
    for child_pid, parent_pid in parents.items():
        children.setdefault(parent_pid, []).append(child_pid)
    total = 0
    stack = [pid]
    while stack:
        current = stack.pop()
        total += cpu_ticks.get(current, 0)
        stack.extend(children.get(current, ()))
    return total / ticks_per_second


def run_tolerant(
    command: Sequence[str],
    *,
    timeout_s: float,
    cwd: Path | None = None,
    env: Mapping[str, str] | None = None,
    stdin: int | None = None,
    encoding: str | None = None,
    errors: str | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run a child under a generous hang guard, with group cleanup.

    `timeout_s` is a hang guard, never a verdict about speed: a child that
    finishes at any speed passes. Only a child that makes no CPU or output
    progress for `timeout_s`, burns more than twice that in CPU, or runs
    past four times it in wall time is reported as hung (raised as
    ``TimeoutExpired``), and the whole process group is killed so
    grandchildren cannot leak and hold fixture locks. Callers pass
    :data:`TIMEOUT_SECONDS` (minutes), so an edition merely starved of CPU
    on a loaded host is never mistaken for a hang
    (cross-differentials-robust).
    """
    stdout_file = tempfile.TemporaryFile(mode="w+")
    stderr_file = tempfile.TemporaryFile(mode="w+")
    proc = subprocess.Popen(  # noqa: S603 - differential harness command
        list(command), stdout=stdout_file, stderr=stderr_file,
        start_new_session=True, text=True, cwd=cwd,
        env=dict(env) if env is not None else None, stdin=stdin,
        encoding=encoding, errors=errors,
    )
    started = time.monotonic()
    last_progress = started
    last_cpu = 0.0
    last_output = 0
    timed_out = False
    while proc.poll() is None:
        now = time.monotonic()
        cpu = _tree_cpu_seconds(proc.pid)
        if cpu is not None and cpu > last_cpu + 0.05:
            last_cpu = cpu
            last_progress = now
        # Output growth is progress too: a child blocked writing to a slow
        # consumer burns almost no CPU, but it is not hung. Growth refreshes
        # only the idle leg — the CPU cap (2x) and wall cap (4x) still bound
        # a child that merely dribbles bytes forever (#1067).
        output = os.fstat(stdout_file.fileno()).st_size + os.fstat(stderr_file.fileno()).st_size
        if output > last_output:
            last_output = output
            last_progress = now
        idle = now - last_progress
        if idle > timeout_s or last_cpu > 2 * timeout_s or now - started > 4 * timeout_s:
            timed_out = True
            try:
                os.killpg(proc.pid, 9)
            except (ProcessLookupError, PermissionError):
                proc.kill()
            break
        time.sleep(0.1)
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        # Bounded even after the kill: an unreapable group must fail this
        # call, never hang the whole differential behind it.
        try:
            os.killpg(proc.pid, 9)
        except (ProcessLookupError, PermissionError):
            proc.kill()
        proc.wait(timeout=5)
    stdout_file.seek(0)
    stderr_file.seek(0)
    stdout = stdout_file.read()
    stderr = stderr_file.read()
    if timed_out:
        raise subprocess.TimeoutExpired(list(command), timeout_s, output=stdout, stderr=stderr)
    return subprocess.CompletedProcess(list(command), proc.returncode, stdout, stderr)


#: No wall-clock budget in this harness decides a verdict
#: (cross-differentials-robust, retiring the #1067 calibration): a
#: success-expecting invocation waits on the fixture's state or files
#: with the generous hang guard in `run_tolerant`, and an
#: expected-timeout case uses a fixture that cannot answer, so expiry is
#: the only outcome at any host speed. There is deliberately no
#: spawn-latency calibration left to widen.


_MESSAGE_ID = re.compile(r"\b\d{20,}-\d+\b")


def _record_sha256_shaped(value: object) -> bool:
    """A raw-record digest exactly as the stop commands demand it."""
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def _normalize_recovery_text(value: str) -> str:
    """Canonicalize the run-specific digests a recovery command carries.

    Token markers are minted per start and a raw ``agent.json`` digest
    hashes that root's own record (its token, clock readings and process
    identity), so neither can agree across edition roots (#3000).
    Presence, shape and the rest of the command -- flags, name,
    ``--keep-slot`` -- are the parity claim; that each digest really
    pins its own record is pinned per edition. Only a well-formed
    ``--expected-record-sha256`` value is canonicalized: a malformed
    digest, and any other 64-hex value, is compared exactly.
    """
    value = re.sub(r"sha256:[0-9a-f]{12}", "sha256:<TOKEN>", value)
    # Agentctl's own internal queue identifiers derive from the
    # generation token (owner 358), so the spelling and the relation
    # between a pair are the parity claim and the digest isn't.
    value = re.sub(r"\b(brief|orientation|revive-orientation|revive-fresh)-[0-9a-f]{12}\b",
                   r"\1-<TOKEN>", value)
    return re.sub(r"(--expected-record-sha256[= ])[0-9a-f]{64}(?![0-9a-f])",
                  r"\1<RECORD_SHA256>", value)

#: Seeded pane number per case root, recorded at case creation. The fake
#: mutates state.pane_id on tab create and move, so output normalisation
#: must key on the seeded base, not the current state value.
_IDENTITY_BASES: dict[str, int] = {}


@dataclass(frozen=True)
class Outcome:
    """One normalized command result."""

    returncode: int
    stdout: str
    stderr: str


def _stop_recovery_arguments(outcome: Outcome) -> tuple[str, ...] | None:
    """Parse one copyable command only when a refusal also explains its reason."""
    prefix = "Recovery command: "
    lines = outcome.stderr.splitlines()
    commands = [line[len(prefix):] for line in lines if line.startswith(prefix)]
    explained = any(
        line.startswith(("agentctl: ", "agentctl stop: ", "herdr-agent: ", "error: "))
        and bool(line.partition(":")[2].strip())
        for line in lines
    )
    if len(commands) != 1 or not explained:
        return None
    try:
        arguments = tuple(shlex.split(commands[0]))
    except ValueError:
        return None
    return arguments if arguments and arguments[0] == "agentctl" else None


@dataclass
class Report:
    """Accumulated cross-edition assertions."""

    checks: int = 0
    failures: list[str] = field(default_factory=list)

    def require(self, label: str, condition: bool, detail: str) -> None:
        self.checks += 1
        if not condition:
            self.failures.append(f"{label}: {detail}")

    def exact(self, label: str, python: Outcome, rust: Outcome, expected_rc: int) -> None:
        self.require(
            label,
            python == rust and python.returncode == expected_rc,
            f"expected rc {expected_rc}; python={python!r} rust={rust!r}",
        )


@dataclass(frozen=True)
class PairCase:
    """Equivalent isolated state roots and protocol fixtures."""

    python_root: Path
    rust_root: Path


_FAKE_HERDR = r'''import fcntl
import json
import os
import shlex
import signal
import subprocess
import sys
import time

root = os.path.dirname(os.path.realpath(__file__))
state_path = os.path.join(root, "state.json")
# One agentctl invocation calls Herdr concurrently, so the whole
# load-modify-save cycle runs under a file lock. Without it two calls
# read the same state, each dropped the other's mutation, and the
# shared temporary name let one rename a file the other had already
# taken or was still writing (owner 358). The lock file is separate
# because save replaces state.json itself, and a lock on a replaced
# inode excludes nobody. Two paths wait on something outside this
# process -- the goal RPC's stdin and the gate's release file -- and
# both drop the lock around the wait, or the lock would serialize
# the very concurrency those cases exist to observe.
state_lock = open(state_path + ".lock", "a+", encoding="utf-8")

def lock_state():
    fcntl.flock(state_lock, fcntl.LOCK_EX)

def unlock_state():
    fcntl.flock(state_lock, fcntl.LOCK_UN)

def load_state():
    with open(state_path, encoding="utf-8") as handle:
        return json.load(handle)

lock_state()
state = load_state()
args = sys.argv[1:]
state.setdefault("calls", []).append(args)
current_pane = state.get("pane_id", "w1:p1")
current_tab = state.get("tab_id", "w1:t1")
current_workspace = state.get("workspace_id", "w1")
current_terminal = state.get("terminal_id", "term-1")
try:
    pane_base = int(current_pane.rsplit("p", 1)[1])
except (IndexError, ValueError):
    pane_base = 1
expected_terminal = None
if (len(args) > 3 and args[2] == "--expect-terminal"
        and args[:2] in (["pane", "send-text"], ["pane", "send-keys"], ["agent", "prompt"])):
    expected_terminal = args[3]
    args = args[:2] + args[4:]

if args == ["goal-rpc"]:
    # Read-only, and its caller may hold it open beside other calls:
    # the snapshot above was taken under the lock, as it always was a
    # snapshot, and nothing here saves one back.
    unlock_state()
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        result = {}
        if request.get("method") == "thread/goal/get":
            # A seeded native goal (#3180) is one Codex already holds
            # without agentctl having typed it in this case.
            goals = ([state["native_goal"]] if state.get("native_goal") else
                     [text[6:] for text in state.get("submitted", []) if text.startswith("/goal ")])
            result = {"goal": None if not goals else {
                "threadId": request["params"]["threadId"], "objective":goals[-1], "status":"active",
                "tokensUsed":1, "timeUsedSeconds":1, "createdAt":1, "updatedAt":1, "tokenBudget":None,
            }}
        print(json.dumps({"id":request["id"], "result":result}), flush=True)
    raise SystemExit(0)

def save():
    temporary = f"{state_path}.{os.getpid()}.tmp"
    with open(temporary, "w", encoding="utf-8") as handle:
        json.dump(state, handle, sort_keys=True)
    os.replace(temporary, state_path)

def envelope(result):
    print(json.dumps({"result": result}, sort_keys=True))

def stand_in(executable):
    # A real process stands in for a harness so its kernel identity can be pinned. It lives
    # exactly as long as this case's directory: the case retires it (pane close, or the
    # differential's cleanup), and it ends by itself once the directory is removed. It never
    # ends on a timer, which a loaded host outran mid-case: the pinned process exited before the
    # case's last command, and agentctl rightly reported its generation changed (#1002).
    loop = f"import os, time\nwhile os.path.isdir({root!r}):\n    time.sleep(1)\n"
    return subprocess.Popen(
        [executable, "-c", loop], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, start_new_session=True,
    )

def outside_case(program):
    # A bare name would be looked up on PATH; a path must stay inside this case directory both
    # with links followed before `..` (the kernel) and with `..` removed first.
    if os.sep not in program:
        return True
    joined = os.path.join(os.getcwd(), program)
    readings = (os.path.realpath(joined), os.path.realpath(os.path.normpath(joined)))
    return any(os.path.commonpath((reading, root)) != root for reading in readings)

def verified_composer():
    # Claude and Codex panes render a composer that clients stage text into and submit from.
    return not state.get("custom_harness") and state.get("harness", "codex") in ("claude", "codex")

def after_write(text):
    global state  # the gate below reads it again after waiting unlocked
    # A typed goal command opens its replacement picker.
    if state.get("goal_menu") and text.startswith("/goal "):
        state["picker_open"] = True
    # A hand edit that lands in this case's queue while a drain is
    # typing the prompt ahead of it (owner 358): selection has
    # already happened, which is exactly the window a drain-start
    # refusal can't see. One edit, on the named submission, and only
    # inside the case directory. The edit may also write whole
    # files, a tombstone being the case a field edit can't spell,
    # and then the path and fields are optional.
    edit = state.get("queue_edit_on_submit")
    if isinstance(edit, dict) and edit.get("text") == text:
        state.pop("queue_edit_on_submit", None)
        writes = []
        if edit.get("path"):
            writes.append((str(edit["path"]), None, edit["fields"]))
        for planted in edit.get("writes") or []:
            writes.append((str(planted["path"]), planted.get("document"), None))
        for relative, planted, fields in writes:
            path = os.path.realpath(os.path.join(root, relative))
            if os.path.commonpath((path, root)) != root:
                print("queue edit outside the case", file=sys.stderr)
                save()
                raise SystemExit(1)
            if fields is not None:
                with open(path, encoding="utf-8") as handle:
                    document = json.load(handle)
                document.update(fields)
            else:
                document = planted
                os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
            temporary = f"{path}.{os.getpid()}.tmp"
            with open(temporary, "w", encoding="utf-8") as handle:
                json.dump(document, handle)
            os.chmod(temporary, 0o600)
            os.replace(temporary, path)
    # Injected transport behavior once a prompt has reached the agent.
    if state.get("run_mode") == "gate":
        save()
        with open(os.path.join(root, "run-entered"), "w", encoding="utf-8") as handle:
            handle.write(text)
        # The cross-process case launches a second sender while this
        # one waits, and whether that sender can reach the pane is the
        # question. Holding the state lock here would answer it for
        # the wrong reason, so the wait runs unlocked and the state is
        # read again under the lock afterwards: whatever the other
        # sender did stays in the document the final save writes,
        # which is what lets the case still catch a missing lock.
        unlock_state()
        try:
            deadline = time.monotonic() + 20
            while not os.path.exists(os.path.join(root, "run-release")):
                if time.monotonic() >= deadline:
                    print("gate timed out", file=sys.stderr)
                    raise SystemExit(1)
                time.sleep(0.01)
        finally:
            lock_state()
        state = load_state()
    if state.get("run_mode") == "fail":
        print("transport lost after write", file=sys.stderr)
        save()
        raise SystemExit(1)

def composer_screen():
    dim = lambda text: "\x1b[2m" + text + "\x1b[22m"
    draft = state.get("composer_draft", "")
    busy = state.get("status") == "working" or state.get("composer_busy")
    if state.get("harness", "codex") == "claude":
        rule = "\u2500" * 40
        lines = ["\u2022 earlier output"]
        for text in state.get("submitted", []):
            # A taken prompt's continuation rows indent under its marker,
            # as the composer draft below does (#2874/#2875).
            rows = text.split("\n")
            lines += ["\u276f " + rows[0]] + ["  " + row for row in rows[1:]] + ["\u25cf accepted"]
        lines.append(rule)
        rows = draft.split("\n") if draft else [""]
        lines.append("\u276f " + rows[0] if draft else "\u276f\xa0")
        lines += ["  " + row for row in rows[1:]]
        lines += [rule, "  auto mode on" + (" \u00b7 esc to interrupt" if busy else "")]
    else:
        lines = ["\u2022 earlier output"]
        for text in state.get("submitted", []):
            rows = text.split("\n")
            lines += ["\u203a " + rows[0]] + ["  " + row for row in rows[1:]] + ["\u2022 accepted"]
        if busy:
            lines.append(state.get("codex_activity", "Working (esc to interrupt)"))
        if draft:
            rows = draft.split("\n")
            lines.append("\u203a " + rows[0])
            lines += ["  " + row for row in rows[1:]]
        else:
            lines.append("\u203a " + dim("Ask Codex to do anything"))
        lines += ["", "  tab to queue message" if busy and draft else
                  state.get("codex_footer", "  model default \u00b7 project")]
    return "\n".join(lines) + "\n"

def revive_fixture():
    # Recovery needs an old idle pane and a distinct newly allocated pane. The kernel
    # processes are children of the test driver, which kills and reaps only those children.
    panes = state.setdefault("revive_panes", {})

    def missing(kind, target):
        print(json.dumps({"error": {"code": kind + "_not_found",
              "message": "missing " + target}}), file=sys.stderr)
        save()
        raise SystemExit(1)

    def pane_at(target):
        pane = panes.get(target)
        if pane is None or pane.get("closed"):
            missing("pane", target)
        return pane

    def presentation(pane_id, pane):
        return {"pane_id":pane_id, "tab_id":pane["tab_id"],
                "workspace_id":pane["workspace_id"]}

    def agent_identity(pane_id, pane):
        return {"name":pane["name"], "pane_id":pane_id, "tab_id":pane["tab_id"],
                "terminal_id":pane["terminal_id"]}

    live = {pane_id:pane for pane_id, pane in panes.items() if not pane.get("closed")}
    if args[:2] == ["pane", "list"]:
        envelope({"panes":[presentation(pane_id, pane) for pane_id, pane in live.items()]})
    elif args[:2] == ["pane", "get"]:
        pane = pane_at(args[2])
        idle = pane.get("empty_shell", True)
        envelope({"pane": {**presentation(args[2], pane), "cwd":root,
            "terminal_id":pane["terminal_id"], "agent":None if idle else pane["harness"],
            "agent_status":"unknown" if idle else pane.get("status", "idle"),
            "agent_session":None if idle else {
                "agent":pane["harness"], "value":pane["session_value"],
            },
        }})
    elif args[:2] == ["pane", "process-info"]:
        pane_id = args[args.index("--pane") + 1]
        pane = pane_at(pane_id)
        shell_pid = state["fixture_shell_pid"]
        if pane.get("empty_shell", True):
            pid, executable = shell_pid, state["fixture_shell_executable"]
        else:
            pid, executable = pane["harness_pid"], "/usr/local/bin/" + pane["harness"]
        envelope({"process_info": {"pane_id":pane_id, "shell_pid":shell_pid,
            "foreground_process_group_id":pid,
            "foreground_processes":[{"pid":pid, "name":os.path.basename(executable),
                "cmdline":executable, "argv":[executable], "executable":executable}],
        }})
    elif args[:2] == ["tab", "create"]:
        number = pane_base + state.get("revive_tabs_created", 0) + 1
        state["revive_tabs_created"] = state.get("revive_tabs_created", 0) + 1
        pane_id, tab_id = "w1:p" + str(number), "w1:t" + str(number)
        panes[pane_id] = {
            "tab_id":tab_id, "workspace_id":args[args.index("--workspace") + 1],
            "terminal_id":"term-" + str(number), "empty_shell":True,
            "label":args[args.index("--label") + 1],
        }
        envelope({"tab":{"tab_id":tab_id}, "root_pane":presentation(pane_id, panes[pane_id])})
    elif args[:2] == ["agent", "start"]:
        pane = pane_at(args[args.index("--pane") + 1])
        index = state.get("revive_launch_count", 0)
        pids = state["revive_harness_pids"]
        if index >= len(pids):
            raise SystemExit("fixture refuses an unplanned extra harness launch")
        launch = args[args.index("--") + 1:]
        session = "session-1"
        for selector in ("--session-id", "--resume", "resume"):
            if selector in launch:
                session = launch[launch.index(selector) + 1]
                break
        pane.update({"name":args[2], "harness":args[args.index("--kind") + 1],
            "harness_pid":pids[index], "session_value":session, "empty_shell":False,
            "status":"idle", "launch_arguments":launch,
        })
        state["revive_launch_count"] = index + 1
        state.setdefault("revive_launch_arguments", []).append(launch)
    elif args[:2] == ["agent", "get"]:
        matches = [(pane_id, pane) for pane_id, pane in live.items()
                   if not pane.get("empty_shell", True) and pane.get("name") == args[2]]
        if len(matches) != 1:
            missing("agent", args[2])
        envelope({"agent":agent_identity(*matches[0])})
    elif args[:2] == ["agent", "list"]:
        envelope({"agents":[agent_identity(pane_id, pane) for pane_id, pane in live.items()
                            if not pane.get("empty_shell", True) and pane.get("name")]})
    elif args[:2] in (["tab", "get"], ["tab", "list"]):
        tabs = [{"tab_id":pane["tab_id"], "workspace_id":pane["workspace_id"],
                 "label":pane["label"], "pane_count":1} for pane in live.values()]
        if args[1] == "list":
            envelope({"tabs":tabs})
        else:
            matches = [tab for tab in tabs if tab["tab_id"] == args[2]]
            if len(matches) != 1:
                missing("tab", args[2])
            envelope({"tab":matches[0]})
    elif args[:2] == ["workspace", "get"]:
        if args[2] != "w1":
            missing("workspace", args[2])
        envelope({"workspace":{"workspace_id":"w1", "label":"project"}})
    elif args[:2] == ["workspace", "list"]:
        envelope({"workspaces":[{"workspace_id":"w1", "label":"project"}]})
    elif args[:2] == ["pane", "read"]:
        pane = pane_at(args[2])
        if args[2] == "w1:p" + str(pane_base + 1) and state.pop("revive_fail_old_read_once", False):
            print("injected old output read interruption", file=sys.stderr)
            save()
            raise SystemExit(1)
        source = args[args.index("--source") + 1]
        if source == "visible" and not pane.get("empty_shell", True):
            state["harness"], state["status"] = pane["harness"], pane.get("status", "idle")
            sys.stdout.write(pane.get("screen") or composer_screen())
        else:
            sys.stdout.write("preserved old terminal output\n")
    elif args[:2] == ["pane", "close"]:
        pane = pane_at(args[2])
        if args[2] == "w1:p" + str(pane_base + 1) and state.pop("revive_fail_old_close_once", False):
            print("injected stale pane close interruption", file=sys.stderr)
            save()
            raise SystemExit(1)
        pane["closed"] = True
        state.setdefault("closed_panes", []).append(args[2])
    elif args[:2] == ["tab", "close"]:
        matches = [pane_id for pane_id, pane in live.items() if pane["tab_id"] == args[2]]
        if len(matches) != 1:
            missing("tab", args[2])
        pane_at(matches[0])["closed"] = True
        state.setdefault("closed_tabs", []).append(args[2])
    elif args[:2] in (["agent", "focus"], ["tab", "focus"]):
        state["focused"] = args[2]
    elif args[:2] == ["tab", "rename"]:
        matches = [pane for pane in live.values() if pane["tab_id"] == args[2]]
        if len(matches) != 1:
            missing("tab", args[2])
        matches[0]["label"] = " ".join(args[3:])
    elif args[:2] == ["agent", "rename"]:
        pane_at(args[2])["name"] = args[3]
    elif args[:2] == ["status", "server"]:
        print("status: running\nversion: 0.8.0\nprotocol: 20\ncapabilities: input-expect")
    elif args[:2] == ["agent", "wait"]:
        envelope({"agent":{"pane_id":args[2], "agent_status":"working"}})
    elif args[:2] == ["pane", "report-agent-session"]:
        pane_at(args[2])["session_value"] = args[args.index("--agent-session-id") + 1]
    elif args[:2] in (["pane", "send-text"], ["pane", "send-keys"], ["agent", "prompt"]):
        # Every input effect is observable, including a replay that never submits a prompt.
        state.setdefault("revive_input_calls", []).append(args)
        if args[:2] == ["agent", "prompt"]:
            state.setdefault("submitted", []).append(args[3])
    else:
        print("unsupported recovery fixture call: " + repr(args), file=sys.stderr)
        save()
        raise SystemExit(2)
    save()

if state.get("revive_mode"):
    revive_fixture()
    raise SystemExit(0)

if expected_terminal is not None and (
        not state.get("input_expect") or expected_terminal != current_terminal):
    print(json.dumps({"error": {"code": "expectation_failed", "message":
        f"pane {args[2]} holds terminal {current_terminal}, expected {expected_terminal}"}}),
        file=sys.stderr)
    save()
    raise SystemExit(1)
if args[:2] == ["pane", "list"]:
    if state.get("offline"):
        print("server unavailable", file=sys.stderr)
        save()
        raise SystemExit(1)
    panes = [] if state.get("closed") or state.get("missing_pane") else [{
        "pane_id": current_pane, "tab_id": current_tab,
        "workspace_id": current_workspace,
    }]
    if state.get("duplicate_recorded_pane"):
        panes.append({"pane_id":current_pane, "tab_id":"w1:duplicate", "workspace_id":"w1"})
    if state.get("extra_pane"):
        panes.append({"pane_id":"w1:p" + str(pane_base + 2), "tab_id":state.get("tab_id", "w1:t1"), "workspace_id":"w1"})
    envelope({"panes": panes})
elif args[:2] == ["pane", "get"]:
    pane = args[2]
    human = pane == "w1:p" + str(pane_base + 2) and state.get("extra_pane")
    if pane != current_pane and not human:
        print("missing pane", file=sys.stderr)
        save()
        raise SystemExit(1)
    envelope({"pane": {
        "pane_id": pane,
        "workspace_id": current_workspace,
        "cwd": root,
        "agent": None if human or state.get("empty_shell") or (state.get("custom_harness") and not state.get("custom_reported")) else state.get("harness", "codex"),
        "agent_status": "unknown" if human or state.get("empty_shell") or (state.get("custom_harness") and not state.get("custom_reported")) else state.get("status", "idle"),
        "agent_session": None if human or state.get("empty_shell") or state.get("sessionless") or (state.get("custom_harness") and not state.get("report_custom_session")) else {"agent": state.get("harness", "codex"), "value": state.get("session_value_override", state.get("session_value", "session-1"))},
        "terminal_id": "term-human" if human else current_terminal,
        "tab_id": current_tab,
    }})
elif args[:2] == ["pane", "process-info"]:
    if state.get("fail_process_info"):
        print("injected process-info failure", file=sys.stderr)
        save()
        raise SystemExit(1)
    shell_pid = state["fixture_shell_pid"]
    shell_executable = state["fixture_shell_executable"]
    if state.get("empty_shell"):
        process_pid = shell_pid
        command = shell_executable
        parsed = [shell_executable]
        foreground_processes = [
            {"pid":process_pid, "name":os.path.basename(shell_executable),
             "cmdline":command, "argv":parsed, "executable":shell_executable}
        ]
        foreground_process_group_id = (
            process_pid + 1 if state.get("idle_shell_busy") else process_pid
        )
    else:
        command = ("/tmp/lookalike/muse" if state.get("wrong_custom_process")
                   else state.get("launch_command", "/usr/local/bin/muse")
                   if state.get("custom_harness") or not state.get("harness_pid")
                   # A native harness shows under its own name, as a real one does.
                   else "/usr/local/bin/" + state.get("harness", "codex"))
        parsed = shlex.split(command)
        executable = parsed[0]
        process_pid = state.get("custom_pid") or state.get("harness_pid") or 200
        foreground_processes = [] if state.get("custom_identity_hidden") else [
            {"pid":process_pid, "name":os.path.basename(executable),
             "cmdline":command, "argv":parsed, "executable":executable}
        ]
        foreground_process_group_id = (
            process_pid + 1 if state.get("wrong_custom_process_group")
            else process_pid if state.get("custom_pid") or state.get("harness_pid") else 200
        )
    for process in foreground_processes:
        if state.get("foreground_argv_mode") == "missing":
            process.pop("argv", None)
        elif state.get("foreground_argv_mode") == "null":
            process["argv"] = None
        elif state.get("foreground_argv_mode") == "empty":
            process["argv"] = []
        elif "foreground_argv_override" in state:
            process["argv"] = state["foreground_argv_override"]
    envelope({"process_info": {
        "pane_id":current_pane, "shell_pid":shell_pid,
        "foreground_process_group_id":foreground_process_group_id,
        "foreground_processes":foreground_processes,
    }})
elif args[:2] == ["tab", "create"]:
    state["closed"] = False
    state["tab_environment"] = [
        args[index + 1] for index, argument in enumerate(args[:-1])
        if argument == "--env"
    ]
    created = state.get("tabs_created", 0) + 1
    state["tabs_created"] = created
    state["pane_id"] = "w1:p" + str(pane_base + created)
    state["tab_id"] = "w1:t" + str(pane_base + created)
    state["tab_label"] = args[args.index("--label") + 1] if "--label" in args else ""
    state["workspace_id"] = args[args.index("--workspace") + 1]
    envelope({"tab": {"tab_id": state["tab_id"]}, "root_pane": {
        "pane_id": state["pane_id"], "tab_id": state["tab_id"], "workspace_id": "w1",
    }})
elif args[:2] == ["pane", "close"]:
    if args[2] != current_pane:
        raise SystemExit("refusing unexpected pane close")
    for key in ("custom_pid", "harness_pid"):
        if state.get(key):
            try:
                os.kill(state[key], signal.SIGTERM)
            except ProcessLookupError:
                pass
    state["closed"] = True
    state.setdefault("closed_panes", []).append(args[2])
elif args[:2] in (["agent", "focus"], ["tab", "focus"]):
    state["focused"] = args[2]
elif args[:2] == ["agent", "start"]:
    state["name"] = args[2]
    state["empty_shell"] = False
    state["harness"] = args[args.index("--kind") + 1]
    state["launch_arguments"] = args[args.index("--") + 1:]
    for selector in ("--session-id", "--resume", "resume"):
        if selector in state["launch_arguments"]:
            state["session_value"] = state["launch_arguments"][state["launch_arguments"].index(selector) + 1]
            break
    state["harness_pid"] = stand_in(sys.executable).pid
    if state.get("startup_timeout"):
        error = state.get("startup_error", {
            "id":"cli:agent:start", "error": {
                "code":"timeout", "message":"timed out waiting for agent startup",
            },
        })
        print(json.dumps(error), file=sys.stderr)
        save()
        raise SystemExit(1)
    if state.get("start_failure"):
        print("startup requires attention", file=sys.stderr)
        save()
        raise SystemExit(1)
elif args[:2] == ["pane", "run"]:
    state["launch_command"] = args[3]
    parsed = shlex.split(args[3])
    state["launch_arguments"] = parsed[1:]
    state["custom_harness"] = True
    if (state.get("report_custom_session") and len(state["launch_arguments"]) >= 2
            and state["launch_arguments"][-2] == "resume"):
        state["session_value"] = state["launch_arguments"][-1]
    if parsed and outside_case(parsed[0]):
        # The harness's rule for a program an edition runs, applied to the one this fixture runs.
        with open(os.path.join(root, "host-cli-guard.jsonl"), "a", encoding="utf-8") as stream:
            stream.write(json.dumps({
                "program": parsed[0], "argv": args, "cwd": os.getcwd(),
                "refused": "the fixture Herdr runs only a program inside its case directory",
            }) + "\n")
        print("cross harness host CLI guard: the fixture Herdr refused to run "
              f"{parsed[0]!r}, which is not inside the case directory", file=sys.stderr)
        save()
        raise SystemExit(127)
    # The wrong identity is another program's: the fixture's own interpreter, not the runtime.
    state["custom_pid"] = stand_in(
        sys.executable if state.get("wrong_custom_process_identity") else parsed[0]
    ).pid
elif args[:2] == ["pane", "report-agent"]:
    state["harness"] = args[args.index("--agent") + 1]
    state["status"] = args[args.index("--state") + 1]
    state["custom_reported"] = True
elif args[:2] == ["agent", "get"]:
    if state.get("offline") or state.get("name") != args[2]:
        print("named agent unavailable", file=sys.stderr)
        save()
        raise SystemExit(1)
    envelope({"agent": {"name":args[2], "pane_id":current_pane, "tab_id":current_tab,
                        "terminal_id":current_terminal}})
elif args[:2] == ["agent", "list"]:
    agents = [] if state.get("closed") or not state.get("name") else [{
        "name": state["name"], "pane_id": current_pane, "tab_id": current_tab,
        "terminal_id": current_terminal,
    }]
    envelope({"agents": agents})
elif args[:2] == ["agent", "rename"]:
    if args[2] != current_pane:
        print("missing pane", file=sys.stderr)
        save()
        raise SystemExit(1)
    state["name"] = args[3]
    envelope({"agent": {"name": args[3], "pane_id": current_pane}})
elif args[:2] == ["tab", "get"]:
    if args[2] != current_tab or state.get("closed"):
        print("missing tab", file=sys.stderr)
        save()
        raise SystemExit(1)
    envelope({"tab": {"tab_id": current_tab, "label": state.get("tab_label", ""),
                      "workspace_id": current_workspace, "pane_count": 1}})
elif args[:2] == ["tab", "list"]:
    tabs = [] if state.get("closed") else [{
        "tab_id": current_tab, "label": state.get("tab_label", ""),
        "workspace_id": current_workspace,
    }]
    envelope({"tabs": tabs})
elif args[:2] == ["tab", "rename"]:
    if state.pop("fail_tab_rename_once", False):
        print("injected tab rename failure", file=sys.stderr)
        save()
        raise SystemExit(1)
    if args[2] != current_tab:
        print("missing tab", file=sys.stderr)
        save()
        raise SystemExit(1)
    state["tab_label"] = " ".join(args[3:])
    envelope({"tab": {"tab_id": current_tab, "label": state["tab_label"],
                      "workspace_id": current_workspace, "pane_count": 1}})
elif args[:2] == ["status", "server"]:
    print("status: running\nversion: 0.8.0\nprotocol: 20")
    if state.get("input_expect"):
        print("capabilities: input-expect")
elif args[:2] == ["pane", "report-agent-session"]:
    state["reported_session"] = args[args.index("--agent-session-id") + 1]
elif args[:2] == ["workspace", "get"]:
    workspace_id = args[2]
    envelope({"workspace": {
        "workspace_id": state.get("workspace_response_id", workspace_id),
        "label": "project-agents" if workspace_id == "w-project" else "project",
    }})
elif args[:2] == ["workspace", "list"]:
    envelope({"workspaces": [
        {"workspace_id":"w1", "label":"project"},
        {"workspace_id":"w-project", "label":"project-agents"},
    ]})
elif args[:2] == ["pane", "move"]:
    if args[2] != current_pane:
        print("missing source pane", file=sys.stderr)
        save()
        raise SystemExit(1)
    destination = args[args.index("--workspace") + 1]
    previous = current_pane
    state["pane_id"] = "w-project:p1"
    state["tab_id"] = "w-project:t1"
    if "--label" in args:
        state["tab_label"] = args[args.index("--label") + 1]
    state["workspace_id"] = destination
    envelope({"move_result": {
        "changed": True,
        "previous_pane_id": previous,
        "pane": {
            "pane_id": state["pane_id"],
            "tab_id": state["tab_id"],
            "workspace_id": destination,
        },
    }})
elif args[:2] == ["agent", "prompt"]:
    state.setdefault("submitted", []).append(args[3])
    after_write(args[3])
elif args[:2] == ["pane", "send-text"]:
    pasted = args[3]
    start, end = "\x1b[200~", "\x1b[201~"
    state["paste_wrapped"] = pasted.startswith(start) and pasted.endswith(end)
    state["custom_draft"] = pasted[len(start):-len(end)] if state["paste_wrapped"] else pasted
    state["custom_submitted"] = False
    if verified_composer():
        state["composer_draft"] = state.get("composer_draft", "") + state["custom_draft"]
    if state.get("custom_exit_after_send_text") and state.get("custom_pid"):
        state["retired_custom_pid"] = state["custom_pid"]
        try:
            os.kill(state["custom_pid"], signal.SIGTERM)
        except ProcessLookupError:
            pass
        state["custom_identity_hidden"] = True
elif args[:2] == ["agent", "wait"]:
    if state.get("goal_menu") and not state.get("confirmed_goal"):
        print("replacement menu requires confirmation", file=sys.stderr)
        save()
        raise SystemExit(1)
    if state.get("wait_mode") == "fail":
        print("working transition unavailable", file=sys.stderr)
        save()
        raise SystemExit(1)
    print(json.dumps({"result": {"agent": {"pane_id": args[2], "agent_status": "working"}}}, sort_keys=True))
elif args[:2] == ["pane", "read"]:
    if state.get("fail_read"):
        print("injected pane read failure", file=sys.stderr)
        save()
        raise SystemExit(1)
    if state.get("extra_pane_on_read"):
        state["extra_pane"] = True
    if state.get("restart_agent_on_read"):
        state["empty_shell"] = False
    if state.get("leave_idle_shell_on_read"):
        state["idle_shell_busy"] = True
    source = args[args.index("--source") + 1]
    if source == "visible" and state.get("terminal_on_visible_read"):
        state["terminal_id"] = state["terminal_on_visible_read"]
    if source == "visible" and state.get("screen"):
        # A goal picker stands only while it is open: after its goal
        # is typed and before a key answers it (#1939: typing over an
        # already-open picker is refused, so the menu this fixture
        # models opens and closes like Codex's own). A closed picker
        # leaves the ordinary composer, draft and history included,
        # so an attributed prompt can be observed and taken (#2838).
        if state.get("goal_menu") and not state.get("picker_open"):
            sys.stdout.write(composer_screen())
        else:
            sys.stdout.write(state["screen"])
    elif source == "visible" and verified_composer():
        sys.stdout.write(composer_screen())
    elif source == "visible" and state.get("custom_harness"):
        prefix = "Muse Code 1.3.0\n\nreasoning effort ultra is not available (gate ultra_reasoning_effort is closed); using xhigh\n"
        divider = "────────────────\n"
        history = "".join("❯ " + text + "\n◆ accepted\n" for text in state.get("submitted", []))
        footer = "watermelon-preview · xhigh · project · " + state.get(
            "custom_permission", "Auto-review") + "\n"
        # A Muse 1.4 turn in progress draws this row right above its editor (#505).
        busy = "◇ Thinking (3s · esc to interrupt)\n" if state.get("custom_busy") else ""
        if state.get("custom_submitted"):
            if state.get("custom_post_error"):
                sys.stdout.write(prefix + history + divider + "❯ " + state["custom_draft"] +
                                 "\nError: retry\n" + divider + footer)
            else:
                sys.stdout.write(prefix + history + "Working...\n" + divider + "❯\n" +
                                 divider + footer)
        elif state.get("custom_draft"):
            sys.stdout.write(prefix + history + busy + divider + "❯ " + state["custom_draft"] +
                             "\n" + divider + footer)
        else:
            sys.stdout.write(prefix + history + busy + divider + "❯\n" + divider + footer)
    elif source == "recent-unwrapped":
        if "read_unwrapped" in state:
            sys.stdout.write(state["read_unwrapped"])
        else:
            # A harness transcript shows each submitted prompt, which read-back looks for.
            sys.stdout.write("agent transcript\n" + "".join(
                text + "\n" for text in state.get("submitted", [])))
    else:
        sys.stdout.write(state.get("read_recent", "fallback transcript\n"))
elif args[:2] == ["pane", "send-keys"] and verified_composer() and state.get("composer_draft"):
    # Enter submits; Tab queues only while the agent is busy.
    if args[3] == "Enter" or (args[3] == "Tab" and state.get("status") == "working"):
        text = state.pop("composer_draft")
        if state.get("run_mode") == "fail-clear":
            # The transport is lost as the key lands and the draft is
            # cleared without ever being submitted (#2874 repeat-text).
            print("transport lost after write", file=sys.stderr)
            save()
            raise SystemExit(1)
        state.setdefault("submitted", []).append(text)
        after_write(text)
elif args[:2] == ["pane", "send-keys"]:
    if state.get("custom_harness") and state.get("custom_draft") and args[3] == "Enter":
        state["custom_submitted"] = True
        if not state.get("custom_clear_without_submit"):
            state.setdefault("submitted", []).append(state["custom_draft"])
    elif state.get("picker_open"):
        # Only an open picker can be answered: an Enter at the idle
        # composer (a submission's follow-up key included) confirms
        # no goal (#2838).
        state["confirmed_goal"] = args[3] == "Enter"
        if args[3] in ("Enter", "Escape"):
            state["picker_open"] = False
else:
    print("unsupported fake Herdr call: " + repr(args), file=sys.stderr)
    save()
    raise SystemExit(2)
save()
'''

_FAKE_MUSE_SKILLS = r'''import json, os, pathlib, shutil, sys
args = sys.argv[1:]
if args == ["exec", "--list-models"]:
    print('a-model\nchosen\nchosen-model\nexample-model\nfake-muse-model\nfixture-a\nfixture-model\nfixture-muse-a\nkiki_gb300_mxfp8_6p2_840_nwr\nlive-model\noffline\nrecovery-model\nselected-model\nshared-model\nstructured\nsynthetic-muse-model')
    raise SystemExit(0)
if args[:2] != ["skills", "install"] or len(args) < 8:
    print("unsupported fake Muse call", file=sys.stderr)
    raise SystemExit(2)
source = pathlib.Path(args[2])
if args[3:5] != ["--scope", "user"] or args[5] != "--name" or args[7] != "--json":
    print("invalid fake Muse install shape", file=sys.stderr)
    raise SystemExit(2)
name = args[6]
if name != "agentctl" or any(value not in ("--force",) for value in args[8:]):
    print("invalid fake Muse install options", file=sys.stderr)
    raise SystemExit(2)
config = os.environ.get("XDG_CONFIG_HOME")
if not config or not os.path.isabs(config):
    print("missing isolated XDG_CONFIG_HOME", file=sys.stderr)
    raise SystemExit(2)
destination = pathlib.Path(config) / "muse" / "skills" / name / "SKILL.md"
if destination.exists() and "--force" not in args:
    print("skill-already-installed", file=sys.stderr)
    raise SystemExit(1)
destination.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
shutil.copyfile(source / "SKILL.md", destination)
destination.chmod(0o600)
log = pathlib.Path(__file__).with_name("muse-skill-calls.jsonl")
with log.open("a", encoding="utf-8") as stream:
    stream.write(json.dumps(args) + "\n")
print(json.dumps({"installed": {"id": name}}))
'''

# Host command-line tools an edition can reach by a bare name on PATH, for example the default
# native goal transport `codex app-server proxy`. A case that reaches one depends on the
# developer's machine: the real tool's output differs between the two runs (per-process paths)
# and can read or change live state of the owner's own agents. Every edition therefore runs with
# a guard directory first on PATH holding one stub per name. A stub records its call and fails;
# the harness reports every recorded call as a failure, so a case must hand both editions a
# fixture explicitly instead of passing on whatever the host has.
#
# Herdr is the exception a PATH stub cannot fully catch. With no `--herdr-bin`, the Rust edition
# searches PATH for `herdr` (and meets the stub), but the Python edition ignores PATH and runs
# `herdr` from fixed install locations (/usr/local/bin, /usr/bin, and bin directories under the
# account database's home directory). `herdr_refusal` therefore refuses, before spawning, every
# invocation that could reach Herdr without naming one inside the case directory.
#
# A stub cannot catch an executable named by an explicit path either. `host_cli_refusal` also
# refuses, before spawning, every invocation that names an executable outside the case directory
# through an option (see EXECUTABLE_OPTIONS and GOAL_COMMAND_OPTION) or through a goal command
# stored in the registry it reads (see STORED_GOAL_COMMAND_KEYS). The fixture Herdr applies the
# same rule to the custom harness program it runs for `pane run`, and the editions get an empty
# standard input, so a request read from it (the `agentctl mcp` server's) cannot name one either.
HOST_CLI_GUARDED = (
    "agentcloudctl", "agentterm", "agy", "claude", "codex", "gh", "herdr", "muse", "opencode",
    "tmux", "wrkslots",
)
HOST_CLI_GUARD_DIRECTORY = "host-cli-guard"
HOST_CLI_GUARD_LOG = "host-cli-guard.jsonl"
_HOST_CLI_GUARD = r'''import json, os, pathlib, sys
stub = pathlib.Path(__file__)
log = stub.resolve().parent.parent / "host-cli-guard.jsonl"
with log.open("a", encoding="utf-8") as stream:
    stream.write(json.dumps({"program": stub.name, "argv": sys.argv[1:], "cwd": os.getcwd()}) + "\n")
print(f"cross harness host CLI guard: refused to run the host {stub.name}", file=sys.stderr)
raise SystemExit(127)
'''


def guarded_path(root: Path, path: str | None) -> str:
    """Put one case root's host CLI guard ahead of every other PATH entry."""
    guard = str(root / HOST_CLI_GUARD_DIRECTORY)
    return guard if not path else guard + os.pathsep + path


# Environment variables that name a host executable outright (the Python edition's headless
# runner reads them in agentctl/foreign/lib.py, wrkslots discovery in agentctl/subagents.py). An
# absolute path in one would bypass the stubs above, so no edition inherits them from the caller:
# an edition that then looks the tool up by its bare name meets the stub and is reported.
AMBIENT_EXECUTABLE_OVERRIDES = {
    "AGENTCTL_CLAUDE_BIN": "claude", "AGENTCTL_CODEX_BIN": "codex",
    "AGENTCTL_WRKSLOTS_BIN": "wrkslots", "AGY_BIN": "agy", "CODEX_BIN": "codex",
    "HERDR_BIN": "herdr", "MUSE_BIN": "muse",
}


def without_ambient_executables(environment: dict[str, str]) -> dict[str, str]:
    """Drop every caller-supplied host executable override from an edition's environment."""
    for variable in AMBIENT_EXECUTABLE_OVERRIDES:
        environment.pop(variable, None)
    # Any harness kind may carry an AGENTCTL_<KIND>_BIN override
    # (#3402), custom kinds included, so the pattern goes too
    # rather than only the kinds a case names today. A case that
    # wants one states it after this scrub, as the harness itself
    # does for Muse.
    for variable in list(environment):
        if variable.startswith("AGENTCTL_") and variable.endswith("_BIN"):
            environment.pop(variable, None)
    # Cases pass --registry explicitly (#1499 tests-touch-live-registry): never
    # inherit a caller's registry default. Auto-migrate is left as the caller
    # set it: cases compare the editions' migration of their own registries.
    environment.pop("AGENTCTL_REGISTRY", None)
    environment.pop("AGENTCTL_LAYOUT_AUTO_MIGRATE", None)
    # The Rust edition's terminal-backend selector: left ambient, it could
    # redirect a case to a real tmux server the harness never stubbed.
    environment.pop("AGENTCTL_TERM_BACKEND", None)
    return environment


# The Git both editions run, and the configuration that overrides whatever a repository sets:
# check-ignore reads the index, and reading the index runs the core.fsmonitor helper.
SYSTEM_GIT = "/usr/bin/git"
GIT_COMMAND_CONFIGURATION = (("core.fsmonitor", "false"),)


def with_case_git(environment: dict[str, str], root: Path) -> dict[str, str]:
    """Give an edition's Git no configuration but the case's own repository.

    Both editions run the system Git (`git check-ignore` in agentctl/profiles.py and
    profiles.rs), and Git runs helper programs that its configuration names, such as
    core.fsmonitor, by absolute path where no PATH stub sees them. So no `GIT_*` variable is
    inherited (GIT_CONFIG_COUNT with GIT_CONFIG_KEY_n/GIT_CONFIG_VALUE_n, and
    GIT_CONFIG_PARAMETERS, add configuration; GIT_DIR and its relatives move the repository),
    the system and global configuration files are not read (the XDG one is already the case's,
    and GIT_CONFIG_GLOBAL replaces it too), and repository discovery stops at the case directory,
    so a repository that encloses the harness directory is not read either. The repository's own
    configuration is still read, along with anything it includes, so GIT_COMMAND_CONFIGURATION
    is given last, at command scope, where it overrides every file. And Git fetches no object
    that a promisor remote should supply: the fetch would run the remote's transport program,
    such as remote.<name>.uploadpack, and reading a skip-worktree `.gitignore` can start one.
    """
    for variable in [name for name in environment if name.startswith("GIT_")]:
        del environment[variable]
    environment["GIT_CONFIG_NOSYSTEM"] = "1"
    environment["GIT_CONFIG_GLOBAL"] = os.devnull
    environment["GIT_CEILING_DIRECTORIES"] = os.path.dirname(os.path.realpath(root))
    environment["GIT_NO_LAZY_FETCH"] = "1"
    environment["GIT_CONFIG_COUNT"] = str(len(GIT_COMMAND_CONFIGURATION))
    for index, (key, value) in enumerate(GIT_COMMAND_CONFIGURATION):
        environment[f"GIT_CONFIG_KEY_{index}"] = key
        environment[f"GIT_CONFIG_VALUE_{index}"] = value
    return environment


# The service manager both editions probe for tab hygiene (#3165). Every unit
# reads the way a real manager answers for one it has never heard of, so a
# case that names no runner sees "no keeper or timer is active" on any host.
_FAKE_SYSTEMCTL = r'''
import sys
args = sys.argv[1:]
if args[:1] == ["--user"]:
    args = args[1:]
command = args[0] if args else ""
if command == "is-active":
    print("inactive")
    raise SystemExit(4)
if command == "is-enabled":
    print("not-found")
    raise SystemExit(4)
if command == "show":
    known = {"LoadState": "not-found", "ActiveState": "inactive",
             "SubState": "dead", "Result": "success", "ExecMainStatus": "0"}
    requested = []
    for index, arg in enumerate(args):
        if arg == "-p" and index + 1 < len(args):
            requested.extend(args[index + 1].split(","))
        elif arg.startswith("--property="):
            requested.extend(arg.partition("=")[2].split(","))
    for name in requested or sorted(known):
        print(f"{name}={known.get(name, '')}")
    raise SystemExit(0)
print(f"fake-systemctl: {command or '(no command)'} is not part of the fixture", file=sys.stderr)
raise SystemExit(1)
'''


def with_case_systemctl(environment: dict[str, str], root: Path) -> dict[str, str]:
    """Give an edition the case's service manager and watch state, not the host's.

    `status` and `list` carry a `tab_hygiene` object judged from
    `systemctl --user` probes and the watch health file, and the harness
    runs the editions one after the other, so ambient answers can change
    between the two invokes and split a pair that agrees on the code
    (#3165): the live keeper restarting flips the detail between "serves
    another registry" and "no keeper or timer is active", a probe that
    times out under load reads unknown for one edition only, and a watch
    pass landing mid-pair moves `last_pass.checked_at`, which the
    both-runners phase read from the host's health file because it set
    the systemctl seam but not the state home. A host without systemctl
    diverged on every status instead. So the case owns both inputs by
    default; a phase that sets either variable itself (the tab-hygiene
    states, which share one fake manager and health file across the
    roots) keeps its own, because `Harness` scrubbed the caller's at
    construction and only a case can put one back.
    """
    environment.setdefault("AGENTCTL_SYSTEMCTL", str(root / "fake-systemctl"))
    # The automatic tab timer is Rust-only and would act on the fake
    # manager, so the harness owns its off-switch the way it owns
    # the manager itself, however the differential was invoked.
    environment["AGENTCTL_TABS_DEFAULT_TIMER"] = "0"
    environment.setdefault("XDG_STATE_HOME", str(root / "xdg-state"))
    return environment


def init_case_repository(root: Path) -> None:
    """Create the repository that a case's editions run Git in, from Git's built-in template.

    `git init` copies a template directory into the new `.git`, including any `config` file
    there, and the caller chooses that directory with GIT_TEMPLATE_DIR or init.templateDir. So
    the harness creates every case repository with the Git environment the editions get.
    """
    subprocess.run(
        [SYSTEM_GIT, "init", "-q", str(root)],
        check=True,
        stdin=subprocess.DEVNULL,
        env=with_case_git(dict(os.environ), root),
    )


FIXTURE_HERDR = ("--herdr-bin", "<HERDR>")
# Commands that print text or read local configuration and never construct a Herdr client. Any
# other command, including an unknown one, must name the fixture Herdr.
HERDR_FREE_COMMANDS = frozenset((
    "--help", "-h", "--version", "-V", "--userguide",
    "capabilities", "profiles", "quickstart", "skill", "userguide",
))
# Global flags either edition accepts before the command that take no value and name no
# executable: command-finding skips them, so the command after one still faces herdr_refusal.
# `--show-tokens` (#2743) only changes how printed tokens are shown.
_GLOBAL_FLAG_OPTIONS = ("--show-tokens",)
# Every option that either agentctl edition accepts before the command and that takes a value: the
# Python root parser's three, and the Rust clap globals (rs/agentctl/src/cli.rs, `struct Cli`),
# which add the agentcloud ones. A test reads both parsers so that a new one cannot hide the
# command from herdr_refusal. Their other options before the command are in HERDR_FREE_COMMANDS
# (terminal: help, version, userguide) or _GLOBAL_FLAG_OPTIONS (skipped while finding the command).
_GLOBAL_VALUE_OPTIONS = (
    "--registry", "--state", "--herdr-bin", "--term-backend", "--tmux-bin", "--tmux-socket",
    "--agentcloudctl-bin", "--agentterm-bin",
    "--agentcloud-url", "--from-session", "-C", "--chdir",
)
# The one short option either edition accepts before the command. It changes the process's
# directory, so the guard folds the whole chain in before judging any relative path, and the
# command-finding scan knows the attached spelling (`-Cproj`) beside the spaced and `=` forms.
_CHDIR_OPTIONS = ("-C", "--chdir")
# Options whose value an edition executes, with the program each one names. The Rust edition
# alone has `--agentcloudctl-bin`, `--agentterm-bin` and `--claude-bin`, which both `inbox watch`
# and `chat run` take and run as `claude agents --json`: the Python edition rejects them as
# unknown, but the Rust edition may already have run the program by then.
EXECUTABLE_OPTIONS = {
    "--herdr-bin": "herdr", "--tmux-bin": "tmux",
    "--agentcloudctl-bin": "agentcloudctl", "--agentterm-bin": "agentterm",
    "--claude-bin": "claude",
}
# The native goal transport: a JSON array that an edition runs as an argv, its first element
# unresolved and so never looked up on PATH when it contains a `/`.
GOAL_COMMAND_OPTION = "--goal-command-json"
# The only goal transport an edition may run, explicit or stored: the case's fake Herdr in the
# mode that answers goal requests on its standard input (`["<HERDR>", "goal-rpc"]`).
GOAL_TRANSPORT_FIXTURE = "fake-herdr"
GOAL_TRANSPORT_ARGUMENTS = ("goal-rpc",)
GOAL_TRANSPORT_DESCRIPTION = (
    f"the case's fixture goal transport (./{GOAL_TRANSPORT_FIXTURE} "
    f"{' '.join(GOAL_TRANSPORT_ARGUMENTS)})"
)
# The registry directory option (`--state` is its alias in both agentctl editions) and each
# edition's default, relative to the working directory: `.agentctl` for agentctl and
# `.herdr-agents` for the herdr-agent compatibility command.
REGISTRY_OPTIONS = ("--registry", "--state")
DEFAULT_REGISTRIES = (".agentctl", ".herdr-agents")
# Record fields that hold a goal transport the editions run when the command line names none:
# `goal_command` in a flat record, `native_command` under `goal` in nested storage.
STORED_GOAL_COMMAND_KEYS = frozenset(("goal_command", "native_command"))
# Commands that ignore `--herdr-bin`: the Python `agentctl chat` builds a default HerdrClient,
# which runs the installed Herdr, so naming the fixture cannot redirect it.
HERDR_BIN_IGNORED_COMMANDS = frozenset(("chat",))
# The `adv` groups (#3351 agentctl-cli-slice2), in listing order. The guard resolves a group
# the way the editions do — an exact name wins, else a unique prefix, and the five start with
# different letters — but it deliberately keeps no table of chat verbs: any verb-shaped token
# under the chat group is chat to the guard, whether it's a full name, a prefix, an ambiguous
# prefix, or a name neither edition has yet. A verb table would be one new chat command away
# from a hole, and this guard may refuse an invocation that would not have run anything.
_ADV_GROUPS = ("delivery", "session", "ops", "recovery", "chat")
_HELP_FLAGS = ("--help", "-h")


def _prefix_chdirs(arguments: Sequence[str]) -> list[str]:
    """Every `-C`/`--chdir` value before the command, in order.

    Only the prefix counts, because `-C` after the command is an unknown option or text to
    both editions, never a directory change. The scan mirrors command-finding: known value
    options in spaced, `=` and attached `-Cproj` forms and known flags, stopping at `--` or
    the first token it cannot place. Terminal flags don't stop it, because both editions
    change directory before help, version or a parse error, so `--help -C ..` leaves the
    case just as `-C .. --help` does.
    """
    options_end = arguments.index("--") if "--" in arguments else len(arguments)
    values: list[str] = []
    index = 0
    while index < options_end:
        token = arguments[index]
        if token in _GLOBAL_VALUE_OPTIONS:
            if token in _CHDIR_OPTIONS and index + 1 < len(arguments):
                values.append(arguments[index + 1])
            index += 2
        elif token.startswith(tuple(f"{option}=" for option in _GLOBAL_VALUE_OPTIONS)):
            if token.startswith(("-C=", "--chdir=")):
                values.append(token.split("=", 1)[1])
            index += 1
        elif token.startswith("-C") and len(token) > 2:
            values.append(token[2:])
            index += 1
        elif token in _GLOBAL_FLAG_OPTIONS or token in ("-h", "--help", "-V", "--version", "--userguide"):
            index += 1
        else:
            break
    return values


def _effective_directory(root: Path, arguments: Sequence[str]) -> str | None:
    """The directory the editions run in after the `-C` chain, or None if it leaves the case.

    A change of directory is the kernel's, so each step follows links before a later `..`
    (os.path.realpath), exactly as chdir does. A missing directory inside the case stays
    inside: the editions refuse it by name before running anything, which is a case worth
    pairing. A chain that leaves the case is refused outright, because every relative
    fixture, registry and default after it would name something outside.
    """
    real_root = os.path.realpath(root)
    directory = real_root
    for value in _prefix_chdirs(arguments):
        joined = value if os.path.isabs(value) else os.path.join(directory, value)
        directory = os.path.realpath(joined)
        if os.path.commonpath((directory, real_root)) != real_root:
            return None
    return directory


def _names_case_file(root: Path, value: str, base: str | None = None) -> bool:
    """Whether an executable value is a file inside the case directory, not an installed name.

    The editions resolve a relative value against their working directory, the case root, whose
    os.getcwd() is its physical path. They canonicalize it in two different ways. The kernel and
    the Rust client follow each symbolic link before a later `..` (os.path.realpath). The Python
    client first removes `..` lexically (os.path.abspath, in client._validated_executable) and
    only then follows links. Given `link -> nested/deeper`, `./link/../herdr` is `nested/herdr`
    to the first and `./herdr` to the second. A value counts only if both readings stay inside
    the case directory.
    """
    return os.sep in value and _inside_case(root, value, base)


def _inside_case(root: Path, value: str, base: str | None = None) -> bool:
    """Whether a path, relative to the running directory, stays inside the case either way.

    The running directory is the case root, or where the `-C` chain landed; containment is
    always the case root, under both readings of `..`.
    """
    real_root = os.path.realpath(root)
    joined = value if os.path.isabs(value) else os.path.join(base or real_root, value)
    readings = (os.path.realpath(joined), os.path.realpath(os.path.normpath(joined)))
    return all(os.path.commonpath((reading, real_root)) == real_root for reading in readings)


def _printed_token(token: str) -> str:
    """The marker printed output carries for a record token (#2743)."""
    return "sha256:" + hashlib.sha256(token.encode("utf-8")).hexdigest()[:12]


def _option_values(tokens: Sequence[str], option: str) -> list[str]:
    """Every value given to a long option, in its spaced and in its `=` form."""
    return [
        tokens[index + 1] for index, value in enumerate(tokens[:-1]) if value == option
    ] + [value.split("=", 1)[1] for value in tokens if value.startswith(f"{option}=")]


def _goal_command_refusal(root: Path, value: str, base: str | None = None) -> str | None:
    """Say why a `--goal-command-json` value could run a program outside the case directory."""
    try:
        command: object = json.loads(value)
    except ValueError:
        return f"{GOAL_COMMAND_OPTION} {value!r} is not JSON, so its program cannot be checked"
    if _runs_goal_fixture(root, command, base):
        return None
    return f"{GOAL_COMMAND_OPTION} {value!r} is not {GOAL_TRANSPORT_DESCRIPTION}"


def _runs_goal_fixture(root: Path, command: object, base: str | None = None) -> bool:
    """Whether a decoded goal command is empty or is exactly the case's fixture goal transport.

    Naming some file inside the case directory is not enough: every case also holds
    `fake-muse-runtime`, a copy of the Python interpreter, which runs whatever program its
    arguments give it. So the program must be GOAL_TRANSPORT_FIXTURE under both readings of `..`
    (see _names_case_file), reached directly or through links inside the case, and the arguments
    must be exactly GOAL_TRANSPORT_ARGUMENTS, the mode in which it answers requests on its
    standard input and starts no process.
    """
    if command == []:
        return True  # both editions reject an empty command before running anything
    if not (
        isinstance(command, list)
        and all(isinstance(word, str) for word in command)
        and tuple(command[1:]) == GOAL_TRANSPORT_ARGUMENTS
        and _names_case_file(root, command[0], base)
    ):
        return False
    real_root = os.path.realpath(root)
    fixture = os.path.join(real_root, GOAL_TRANSPORT_FIXTURE)
    program: str = command[0]
    joined = program if os.path.isabs(program) else os.path.join(base or real_root, program)
    readings = (os.path.realpath(joined), os.path.realpath(os.path.normpath(joined)))
    return all(reading == fixture for reading in readings)


def _stored_goal_commands(document: bytes) -> list[object]:
    """Every value of a STORED_GOAL_COMMAND_KEYS field at any depth, duplicate keys included."""
    found: list[object] = []

    def pairs(items: list[tuple[str, object]]) -> dict[str, object]:
        found.extend(value for key, value in items if key in STORED_GOAL_COMMAND_KEYS)
        return dict(items)

    try:
        json.loads(document, object_pairs_hook=pairs)
    except (ValueError, RecursionError):
        # Not JSON to this parser, so not to the Python edition, which reads records with the same
        # parser, or to the Rust edition, whose parser accepts less: neither can run a command
        # from it. Nesting past this parser's recursion limit is the same refusal, and a case
        # that plants a damaged queue document mustn't crash the guard before either edition runs.
        return []
    return found


def stored_goal_command_refusal(root: Path, arguments: Sequence[str], base: str | None = None) -> str | None:
    """Say why a goal command stored in the registry an invocation reads could run a host program.

    Without `--goal-command-json` an edition runs the command stored in the agent record, so a
    seeded record is as much an input as the command line. Every registry the invocation could
    read must stay inside the case directory: each value of a REGISTRY_OPTIONS option anywhere,
    and both defaults always, because a token that only looks like the option (text after a `--`)
    leaves the default in effect. Each is read under both readings of `..` (see
    _names_case_file): `./link/../registry` is one directory to the kernel and another to an
    edition that removes `..` first. Every directory and record file under it must stay inside
    too, symbolic links followed; a directory that cannot be listed is refused, since an edition
    may still open a record in it by name. Every stored command must be null, empty, or the case's
    fixture goal transport (_runs_goal_fixture).
    """
    registries = [
        *(value for option in REGISTRY_OPTIONS for value in _option_values(arguments, option)),
        *DEFAULT_REGISTRIES,
    ]
    # Discovery walks up from the running directory, so a `-C` into a nested directory can
    # reach an ancestor's `.agentctl` that neither default names. Every ancestor registry
    # at or below the case root joins the checked set, as an absolute path.
    if base is not None:
        real_root = os.path.realpath(root)
        ancestor = base
        while True:
            registries.append(os.path.join(ancestor, ".agentctl"))
            if ancestor == real_root:
                break
            ancestor = os.path.dirname(ancestor)
    for registry in registries:
        if not _inside_case(root, registry, base):
            return (
                f"registry {registry!r} is outside the case directory, so the goal commands "
                "stored there cannot be checked"
            )
    real_root = os.path.realpath(root)
    visited: set[str] = set()
    for registry in registries:
        joined = registry if os.path.isabs(registry) else os.path.join(base or real_root, registry)
        for start in dict.fromkeys((joined, os.path.normpath(joined))):
            errors: list[OSError] = []
            for directory, subdirectories, files in os.walk(
                start, onerror=errors.append, followlinks=True
            ):
                if os.path.realpath(directory) in visited:
                    subdirectories.clear()  # a link back to a directory already read
                    continue
                visited.add(os.path.realpath(directory))
                for path in (directory, *(os.path.join(directory, name) for name in files)):
                    if not _inside_case(root, path):
                        return (
                            f"registry {registry!r} links to {os.path.realpath(path)!r} outside "
                            "the case directory, so the goal commands stored there cannot be "
                            "checked"
                        )
                for name in files:
                    record = os.path.join(directory, name)
                    # Records are `agent.json` in both editions; a FIFO or a dangling link is no
                    # record.
                    if not name.endswith(".json") or not os.path.isfile(record):
                        continue
                    try:
                        with open(record, "rb") as stream:
                            document = stream.read()
                    except OSError:
                        continue  # unreadable to the editions too: they run as the same user
                    for command in _stored_goal_commands(document):
                        if command is not None and not _runs_goal_fixture(root, command, base):
                            return (
                                f"{record!r} stores the goal command {command!r}, which is not "
                                f"{GOAL_TRANSPORT_DESCRIPTION}"
                            )
            for error in errors:
                # A registry that does not exist yet stores nothing; any other failure to list a
                # directory leaves records in it unread.
                if not (isinstance(error, FileNotFoundError) and error.filename == start):
                    return (
                        f"registry {registry!r} could not be read completely ({error}), so the "
                        "goal commands stored there cannot be checked"
                    )
    return None


def host_cli_refusal(root: Path, arguments: Sequence[str]) -> tuple[str, str] | None:
    """Name the host program an invocation could run, and why, or return None if it cannot.

    Three kinds of reach are refused before either edition starts. An option that names an
    executable (EXECUTABLE_OPTIONS, GOAL_COMMAND_OPTION) must name a file inside the case
    directory wherever it appears, before or after a `--`: after a root-level `--`, the Python
    subcommand parser reads its remaining tokens as options again, so a later token is not always
    text. A goal command stored in the registry must too (`stored_goal_command_refusal`). Then
    `herdr_refusal` refuses an invocation that would run the installed Herdr by default. The
    check is deliberately conservative: it may refuse an invocation that would not have run the
    program, never the reverse.
    """
    base = _effective_directory(root, arguments)
    if base is None:
        return "herdr", "the -C chain leaves the case directory, so relative fixtures and registries cannot be checked"
    for option, program in EXECUTABLE_OPTIONS.items():
        for value in _option_values(arguments, option):
            if not _names_case_file(root, value, base):
                return program, f"{option} {value!r} is not a fixture inside the case directory"
    for value in _option_values(arguments, GOAL_COMMAND_OPTION):
        reason = _goal_command_refusal(root, value, base)
        if reason is not None:
            return "goal-command", reason
    reason = stored_goal_command_refusal(root, arguments, base)
    if reason is not None:
        return "goal-command", reason
    reason = herdr_refusal(root, arguments)
    return None if reason is None else ("herdr", reason)


def _adv_group(token: str) -> str | None:
    """The group a token names inside `adv`, or None when it names none of the five."""
    if not token:
        return None
    if token in _ADV_GROUPS:
        return token
    candidates = [group for group in _ADV_GROUPS if group.startswith(token)]
    return candidates[0] if len(candidates) == 1 else None


def _could_be_chat(tokens: Sequence[str]) -> bool:
    """Whether a token could be the chat group, spelled in full or as a prefix."""
    return any(token and "chat".startswith(token) for token in tokens)


def _adv_shape(arguments: Sequence[str], index: int, options_end: int) -> str:
    """Classify an `adv` in command position as "free", "chat", or "command".

    "free" is only a proven listing or help page, with every token that proves it before the
    first `--`: a bare `adv`, a bare group (`adv r` lists recovery), help at either level, and a
    verb with a help flag immediately after it (`adv chat run --help` prints the verb's help in
    both editions, as `chat run --help` does). A help flag after `--` asks for nothing, so
    `-- adv chat run --help` stays chat. "chat" is anything that could reach the chat commands,
    which ignore `--herdr-bin`: a verb-shaped token under the chat group however it's spelled
    (`adv chat run`, `adv c r`, an ambiguous prefix, a verb that doesn't exist yet — the guard
    keeps no verb table, for the reason _ADV_GROUPS gives), an option inside the chat group, and
    a shape the guard can't place at all (an option inside `adv`, an unknown group) when a later
    token could be the chat group. Everything else is "command", an ordinary command that must
    name the fixture: a moved verb in the other groups, an unknown group or verb, a middle
    global the editions refuse, and a listing after `--`.
    """
    if index + 1 >= len(arguments):
        return "free" if index < options_end else "command"
    group_token = arguments[index + 1]
    if group_token in _HELP_FLAGS:
        return "free" if index + 1 < options_end else "command"
    if group_token.startswith("-"):
        # An option inside `adv` (--registry, --, ...) is a usage error in both editions, but
        # the guard doesn't trust that with the host's Herdr: where the group would start is
        # unknown, because the option may or may not take the next token as its value.
        return "chat" if _could_be_chat(arguments[index + 2:]) else "command"
    group = _adv_group(group_token)
    if group is None:
        return "chat" if _could_be_chat(arguments[index + 2:]) else "command"
    if index + 2 >= len(arguments):
        return "free" if index + 1 < options_end else "command"
    verb = arguments[index + 2]
    if verb in _HELP_FLAGS:
        return "free" if index + 2 < options_end else "command"
    if verb.startswith("-"):
        return "chat" if group == "chat" else "command"
    if index + 3 < options_end and arguments[index + 3] in _HELP_FLAGS:
        return "free"
    return "chat" if group == "chat" else "command"


def _command_index(arguments: Sequence[str]) -> int:
    """Where the command stands: the first token after the globals and any root `--`.

    The one command-finding scan, shared by the guard and by the differential's own helpers,
    so a word that only stands where a command could be — `start` as an agent's name under
    `adv`, `adv` as a registry value — isn't read as the command by either of them. A token
    the scan can't place ends it, which is where an unrecognized option lands.
    """
    options_end = arguments.index("--") if "--" in arguments else len(arguments)
    index = 0
    while index < len(arguments):
        if index == options_end:
            index += 1
        elif index < options_end and arguments[index] in _GLOBAL_VALUE_OPTIONS:
            index += 2
        elif index < options_end and arguments[index].startswith(
            tuple(f"{option}=" for option in _GLOBAL_VALUE_OPTIONS)
        ):
            index += 1
        elif index < options_end and arguments[index] in _GLOBAL_FLAG_OPTIONS:
            index += 1
        elif index < options_end and arguments[index].startswith("-C") and len(arguments[index]) > 2 and not arguments[index].startswith("-C="):
            index += 1  # attached -Cproj; -C=DIR already matched the `=` branch above
        else:
            break
    return index


def herdr_refusal(root: Path, arguments: Sequence[str]) -> str | None:
    """Say why an invocation would run the installed Herdr by default, or None if it would not.

    Call it through `host_cli_refusal`, which first refuses every `--herdr-bin` that names
    something outside the case directory. Tokens after the first `--` may be positional text, so
    a `--herdr-bin` there never admits an invocation, and a help flag there asks for nothing. The
    command is the first token after the global options (_GLOBAL_VALUE_OPTIONS, spaced or `=`);
    the Rust edition accepts more of them than the Python one, so `--from-session=ID chat` is a
    Chat command to it. An `adv` there is unwrapped by `_adv_shape` (#3351 agentctl-cli-slice2),
    because `adv chat run` is the same Chat command with a longer name, and so is any prefix of
    it. The herdr-agent editions share this guard and have no `adv` at all, which costs them
    nothing: a listing shape they'd only refuse as an invalid command runs, and a chat shape is
    refused for them too, rather than trusted to stay invalid.
    """
    options_end = arguments.index("--") if "--" in arguments else len(arguments)
    named = _option_values(arguments[:options_end], "--herdr-bin")
    index = _command_index(arguments)
    if index >= len(arguments):
        return None
    if index < options_end and arguments[index] in HERDR_FREE_COMMANDS:
        return None
    if index < options_end and arguments[index].startswith("-"):
        # An option that is not a global of either agentctl edition, so where the command starts
        # is unknown: a command that ignores --herdr-bin may follow it, spelled as `chat` or
        # hidden under an `adv` whose group is only a prefix (`--bogus adv c r`). A herdr-agent
        # option such as --pane lands here too, since the guard's globals are agentctl's.
        for later_index in range(index + 1, len(arguments)):
            later = arguments[later_index]
            if later in HERDR_BIN_IGNORED_COMMANDS or (
                later == "adv" and _adv_shape(arguments, later_index, options_end) == "chat"
            ):
                return (
                    f"{later!r} follows the unrecognized option {arguments[index]!r}, so it may "
                    "be the command, which ignores --herdr-bin and runs the Herdr installed on "
                    "this host"
                )
    if arguments[index] == "adv":
        shape = _adv_shape(arguments, index, options_end)
        if shape == "free":
            return None
        if shape == "chat":
            return (
                f"{list(arguments[index:index + 3])!r} may reach 'chat', which ignores "
                "--herdr-bin and runs the Herdr installed on this host"
            )
        # An ordinary moved verb, or a shape the editions refuse: it faces the fixture rule
        # below exactly as its old spelling does.
    if index + 1 < options_end and arguments[index + 1] in _HELP_FLAGS:
        return None
    if arguments[index] in HERDR_BIN_IGNORED_COMMANDS:
        # `chat run --help` prints the verb's help and exits, in both editions, so it's the
        # one chat shape besides `chat --help` the guard admits. The verb itself isn't checked
        # against a table: an unknown one is a usage error, also before any client exists.
        if (index + 2 < options_end and not arguments[index + 1].startswith("-")
                and arguments[index + 2] in _HELP_FLAGS):
            return None
        return f"{arguments[index]!r} ignores --herdr-bin and runs the Herdr installed on this host"
    if named:
        return None
    return (
        f"{arguments[index]!r} has no --herdr-bin, so the editions would run the Herdr installed "
        "on this host"
    )


#: Keep a failing run's fixture tree for inspection when this is 1 (#1917).
KEEP_TEST_TMP_ENV = "AGENT_UTILS_KEEP_TEST_TMP"


class _SignalCleanedTempDir:
    """A fixture temp root removed on exit, including on SIGTERM/SIGINT.

    A CPU-timeout kill (SIGTERM) otherwise leaks the whole fixture tree
    under /tmp (about a gigabyte per step) because the usual context
    cleanup never runs. The handler removes the tree, then exits with
    the conventional 128+signal status. A failed run (an exception, a
    divergent verdict marked with `fail`, or a signal) keeps its tree
    only when AGENT_UTILS_KEEP_TEST_TMP=1, and says where; a passing
    run never keeps it (#1917 cross-test-tmp-cleanup-and-snapshot-prune).
    """

    def __init__(self, prefix: str) -> None:
        self._prefix = prefix
        self.root: Path | None = None
        self._failed = False
        self._previous: dict[int, object] = {}

    def fail(self) -> None:
        """Mark the verdict failed, so the keep opt-in can retain the tree."""
        self._failed = True

    def __enter__(self) -> Path:
        root = Path(tempfile.mkdtemp(prefix=self._prefix))
        self.root = root

        def _terminate(signum: int, _frame: object) -> None:
            if os.environ.get(KEEP_TEST_TMP_ENV) == "1":
                print(
                    f"kept test temp tree at {root} ({KEEP_TEST_TMP_ENV}=1)",
                    file=sys.stderr,
                    flush=True,
                )
            else:
                shutil.rmtree(root, ignore_errors=True)
            os._exit(128 + signum)

        for name in ("SIGTERM", "SIGINT"):
            sig = getattr(signal, name, None)
            if sig is None:
                continue
            try:
                self._previous[sig] = signal.signal(sig, _terminate)
            except (ValueError, OSError):
                pass  # Not the main thread: normal cleanup still applies.
        return root

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: object,
    ) -> None:
        del exc, traceback
        if exc_type is not None:
            self._failed = True
        for sig, handler in self._previous.items():
            signal.signal(sig, handler)  # type: ignore[arg-type]
        self._previous.clear()
        if self.root is not None:
            if self._failed and os.environ.get(KEEP_TEST_TMP_ENV) == "1":
                print(
                    f"kept test temp tree at {self.root} ({KEEP_TEST_TMP_ENV}=1)",
                    file=sys.stderr,
                    flush=True,
                )
            else:
                shutil.rmtree(self.root, ignore_errors=True)


def _signal_cleaned_tempdir(prefix: str) -> _SignalCleanedTempDir:
    return _SignalCleanedTempDir(prefix)


class Harness:
    """Create paired fixtures and invoke both implementations."""

    def __init__(self, root: Path, python: Sequence[str], rust: Sequence[str]) -> None:
        # The caller's service manager and watch state are ambient inputs
        # a pair can't agree on (with_case_systemctl); drop them here so
        # only a case that sets its own can put either back.
        os.environ.pop("AGENTCTL_SYSTEMCTL", None)
        os.environ.pop("XDG_STATE_HOME", None)
        self.root = root
        self.python = tuple(python)
        self.rust = tuple(rust)
        # The hermetic tests deliberately run one edition on both
        # sides, and a comparison must know that: the intended
        # Python/Rust difference `_intended_unowned` allows is not
        # a difference one program may have with itself. Exact argv
        # is the identity, since that is all a caller hands over.
        self.same_edition = self.python == self.rust
        self.serial = 0
        self.case_roots: list[Path] = []
        shell = os.path.realpath("/bin/bash")
        self.fixture_shell = subprocess.Popen(
            [shell, "--noprofile", "--norc"],
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        self.replacement_shell = subprocess.Popen(
            [shell, "--noprofile", "--norc"],
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        self.fixture_shell_executable = shell

    def close(self) -> None:
        """Reap only the two shell generations created by this differential."""
        for process in (self.fixture_shell, self.replacement_shell):
            if process.stdin is not None:
                process.stdin.close()
            if process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    # Killed but unreaped within the bound: closing the
                    # harness must still finish; the session leader holds
                    # no fixture state the verdicts read.
                    pass

    def case(self, label: str, state: Mapping[str, object] | None = None) -> PairCase:
        self.serial += 1
        safe = re.sub(r"[^A-Za-z0-9_.-]+", "-", label).strip("-") or "case"
        base = self.root / f"{self.serial:03d}-{safe}"
        python_root = base / "python" / "project"
        rust_root = base / "rust" / "project"
        initial: dict[str, object] = {
            "status": "idle",
            "calls": [],
            "submitted": [],
            "fixture_shell_pid": self.fixture_shell.pid,
            "fixture_shell_executable": self.fixture_shell_executable,
        }
        if state is not None:
            initial.update(state)
        for index, root in enumerate((python_root, rust_root)):
            root.mkdir(parents=True, mode=0o700)
            # A pane identity unique to this root (and, via the pid, to
            # this run): the editions' target locks are keyed by pane id
            # alone in the host account state, so two roots (or two runs)
            # sharing w1:p1 make their drains exclude each other for the
            # full send deadline. Outcomes and state reads normalize the
            # identity back to w1:p1 / term-1 for comparison.
            pane_number = (os.getpid() % 10000) * 10000 + self.serial * 10 + index
            _IDENTITY_BASES[str(root)] = pane_number
            root_initial = {
                "pane_id": f"w1:p{pane_number}",
                "tab_id": f"w1:t{pane_number}",
                "terminal_id": f"term-{pane_number}",
                "identity_base": pane_number,
                **initial,
            }
            fixture = root / "fake-herdr"
            fixture.write_text(f"#!{sys.executable}\n{_FAKE_HERDR}", encoding="utf-8")
            fixture.chmod(0o700)
            fake_systemctl = root / "fake-systemctl"
            fake_systemctl.write_text(
                f"#!{sys.executable}\n{_FAKE_SYSTEMCTL}", encoding="utf-8"
            )
            fake_systemctl.chmod(0o700)
            fake_muse = root / "fake-muse-skills"
            fake_muse.write_text(
                f"#!{sys.executable}\n{_FAKE_MUSE_SKILLS}", encoding="utf-8"
            )
            fake_muse.chmod(0o700)
            fake_muse_runtime = root / "fake-muse-runtime"
            shutil.copyfile(sys.executable, fake_muse_runtime)
            fake_muse_runtime.chmod(0o700)
            # A relocated interpreter finds its standard library from its own place, so its copy
            # would exit at startup. This is how a virtual environment's copy finds it (#701).
            home = os.path.dirname(os.path.realpath(sys.executable))
            (root / "pyvenv.cfg").write_text(f"home = {home}\n", encoding="utf-8")
            # The interpreter copy runs this for `exec --list-models`,
            # so catalogue probing keeps the runtime's process identity.
            (root / "exec").write_text(
                "import sys\n"
                "print('a-model\\nchosen\\nchosen-model\\nexample-model\\nfake-muse-model\\nfixture-a\\nfixture-model\\nfixture-muse-a\\nkiki_gb300_mxfp8_6p2_840_nwr\\nlive-model\\noffline\\nrecovery-model\\nselected-model\\nshared-model\\nstructured\\nsynthetic-muse-model') if sys.argv[1:] == ['--list-models'] else sys.exit(2)\n",
                encoding="utf-8")
            (root / "state.json").write_text(
                json.dumps(root_initial, sort_keys=True), encoding="utf-8"
            )
            guard = root / HOST_CLI_GUARD_DIRECTORY
            guard.mkdir(mode=0o700)
            for program in HOST_CLI_GUARDED:
                stub = guard / program
                stub.write_text(f"#!{sys.executable}\n{_HOST_CLI_GUARD}", encoding="utf-8")
                stub.chmod(0o700)
            self.case_roots.append(root)
        return PairCase(python_root, rust_root)

    def host_cli_calls(self) -> list[str]:
        """Describe every host CLI guard call recorded in any case root so far."""
        calls: list[str] = []
        for root in self.case_roots:
            log = root / HOST_CLI_GUARD_LOG
            if not log.exists():
                continue
            case = root.relative_to(self.root)
            for line in log.read_text(encoding="utf-8").splitlines():
                calls.append(f"{case}: {line}")
        return calls

    @staticmethod
    def refuse_host_cli(root: Path, argv: Sequence[str]) -> str | None:
        """Record and return the refusal for an invocation that could reach a host program."""
        refusal = host_cli_refusal(root, argv)
        if refusal is None:
            return None
        program, reason = refusal
        with (root / HOST_CLI_GUARD_LOG).open("a", encoding="utf-8") as stream:
            stream.write(json.dumps({
                "program": program, "argv": list(argv), "cwd": str(root), "refused": reason,
            }) + "\n")
        return reason

    def require_no_host_cli(self, report: Report) -> None:
        """Fail the report when any edition, in any case, reached a guarded host CLI."""
        calls = self.host_cli_calls()
        report.require(
            "harness/no-host-cli", not calls,
            f"{len(calls)} call(s) reached a host CLI instead of a fixture: {calls!r}",
        )

    def invoke(self, case: PairCase, arguments: Sequence[str]) -> tuple[Outcome, Outcome]:
        return (
            self._invoke_one(self.python, case.python_root, arguments),
            self._invoke_one(self.rust, case.rust_root, arguments),
        )

    def _invoke_one(
        self, command: Sequence[str], root: Path, arguments: Sequence[str]
    ) -> Outcome:
        pane_id, terminal_id = _fixture_identity(root)
        tab_id = pane_id.replace(":p", ":t", 1)

        def expand(value: str) -> str:
            value = value.replace("<ROOT>", str(root)).replace("<HERDR>", str(root / "fake-herdr"))
            value = value.replace("<PANE>", pane_id).replace("<TAB>", tab_id)
            value = value.replace("<TERMINAL>", terminal_id)
            if value == "w1:p1":
                return pane_id
            if value == "w1:t1":
                return tab_id
            if value == "term-1":
                return terminal_id
            return value

        expanded = [expand(value) for value in arguments]
        refusal = self.refuse_host_cli(root, expanded)
        if refusal is not None:
            return _normalize(Outcome(
                127, "", f"cross harness host CLI guard: refused to run the editions: {refusal}\n",
            ), root)
        environment = with_case_systemctl(
            with_case_git(without_ambient_executables(dict(os.environ)), root), root)
        existing = environment.get("PYTHONPATH", "")
        local = str(REPO_ROOT / "py")
        environment["PYTHONPATH"] = local if not existing else local + os.pathsep + existing
        environment.update({"LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "NO_COLOR": "1", "HERDR_WORKSPACE_ID": "w1"})
        for harness_name in ("AGENTS", "CODEX", "CLAUDE"):
            environment[f"AGENTCTL_{harness_name}_SKILLS_DIR"] = str(
                root / "skill-homes" / harness_name.lower()
            )
        fixture_state = _state(root)
        environment["PATH"] = guarded_path(
            root,
            str(root / "hostile-bin") if fixture_state.get("hostile_path")
            else environment.get("PATH"),
        )
        environment["AGENTCTL_MUSE_BIN"] = (
            str(root / "missing-muse")
            if fixture_state.get("missing_custom_executable")
            else str(root / "fake-muse-skills")
            if tuple(arguments[:2]) == ("skill", "install")
            else str(root / "fake-muse-runtime")
        )
        environment["XDG_CONFIG_HOME"] = str(root / "xdg-config")
        empty_environment = fixture_state.get("empty_environment", [])
        if not isinstance(empty_environment, list) or any(
            not isinstance(variable, str) for variable in empty_environment
        ):
            raise TypeError("empty_environment fixture must contain strings")
        if any(variable.startswith("GIT_") for variable in empty_environment):
            # An empty value would undo with_case_git: GIT_NO_LAZY_FETCH= turns fetching back on.
            raise TypeError("empty_environment fixture may not change the editions' Git variables")
        for variable in empty_environment:
            environment[variable] = ""
        try:
            completed = run_tolerant(
                [*command, *expanded],
                timeout_s=TIMEOUT_SECONDS,
                cwd=root,
                env=environment,
                # Not the caller's: the `agentctl mcp` server would read requests from it, and a
                # request can name a goal command after the guard has checked the command line.
                stdin=subprocess.DEVNULL,
                encoding="utf-8",
                errors="replace",
            )
            outcome = Outcome(completed.returncode, completed.stdout, completed.stderr)
        except subprocess.TimeoutExpired as error:
            outcome = Outcome(
                124,
                _decode(error.stdout),
                _decode(error.stderr) + "\nTIMEOUT\n",
            )
        return _normalize(outcome, root)


def _decode(value: bytes | str | None) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return value


def _fixture_identity(root: Path) -> tuple[str, str]:
    """This root's unique pane and terminal identities (w1:p1 / term-1 by default)."""
    try:
        state = json.loads((root / "state.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return "w1:p1", "term-1"
    if not isinstance(state, dict):
        return "w1:p1", "term-1"
    pane = state.get("pane_id")
    terminal = state.get("terminal_id")
    return (
        pane if isinstance(pane, str) else "w1:p1",
        terminal if isinstance(terminal, str) else "term-1",
    )


def _identity_base(root: Path) -> int:
    """The seeded pane number for this root, stable across state mutation."""
    recorded = _IDENTITY_BASES.get(str(root))
    if recorded is not None:
        return recorded
    try:
        state = json.loads((root / "state.json").read_text(encoding="utf-8"))
        seeded = state.get("identity_base") if isinstance(state, dict) else None
        if isinstance(seeded, int):
            return seeded
        pane = state.get("pane_id") if isinstance(state, dict) else None
        return int(str(pane).rsplit("p", 1)[1])
    except (OSError, ValueError, IndexError):
        return 1


def _normalize(outcome: Outcome, root: Path) -> Outcome:
    # Canonicalise this root's whole identity family: the seeded shell
    # pane is the base; each tab create allocates base+1, base+2, ...
    # within the family (roots are spaced by ten). The shell and the
    # first started pane were one pane (w1:p1) before per-root seeding,
    # so both map to w1:p1; later allocations (revived panes,
    # previous_pane_id, candidate journals) map to w1:p2, w1:p3, ...
    base = _identity_base(root)

    def text(value: str) -> str:
        value = value.replace(str(root), "<ROOT>")
        for offset in range(9, -1, -1):
            canonical = max(offset, 1)
            value = re.sub(rf"w1:p{base + offset}(?!\d)", f"w1:p{canonical}", value)
            value = re.sub(rf"w1:t{base + offset}(?!\d)", f"w1:t{canonical}", value)
            value = re.sub(rf"term-{base + offset}(?!\d)", f"term-{canonical}", value)
        return _MESSAGE_ID.sub("<MESSAGE_ID>", value)

    return Outcome(outcome.returncode, text(outcome.stdout), text(outcome.stderr))


def _state(root: Path) -> dict[str, object]:
    raw: object = json.loads((root / "state.json").read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise AssertionError("fake Herdr state is not an object")
    return {str(key): value for key, value in raw.items()}


#: The sender header ``agentctl send`` opens every prompt with (#609 sender-header-mandatory):
#: ``[from SENDER via ROUTE( · KEY: VALUE)*]`` on a line of its own.
SENDER_HEADER = re.compile(r"\[from [^\s\]·]+ via [^\]·\n]+(?: · [a-z-]+: [^\]·\n]+)*\]\n")


def _submitted(root: Path) -> list[object] | None:
    """The prompts the fixture saw submitted, each without the sender header it opens with."""
    values = _state(root).get("submitted")
    if not isinstance(values, list):
        return None
    return [SENDER_HEADER.sub("", value, count=1) if isinstance(value, str) and SENDER_HEADER.match(value)
            else value for value in values]


def _queue_snapshot(root: Path, queue: str) -> dict[str, object]:
    queue_root = root / queue
    snapshot: dict[str, object] = {}
    if not queue_root.exists():
        return snapshot
    for path in sorted(queue_root.rglob("*")):
        relative = path.relative_to(queue_root).as_posix()
        if path.is_dir() or relative.startswith(".") or relative == "target.json":
            continue
        if path.suffix == ".json" or path.name.endswith(".json.error"):
            try:
                value: object = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
                snapshot[_MESSAGE_ID.sub("<MESSAGE_ID>", relative)] = path.read_bytes().hex()
                continue
            if isinstance(value, dict):
                pane_id, terminal_id = _fixture_identity(root)
                tab_id = pane_id.replace(":p", ":t", 1)

                def canon(item: object) -> object:
                    if isinstance(item, str):
                        # Fixture panes are unique per root (w1:p<seed>); a
                        # snapshot rooted at an archive directory has no
                        # state.json to name its root's pane, so pane and
                        # tab spellings canonicalize by shape as well —
                        # a delivery_pane stamp (#2874) must compare equal
                        # before and after archiving.
                        return _normalize_recovery_text(re.sub(
                            r"w1:t\d+", "w1:t1",
                            re.sub(r"w1:p\d+", "w1:p1",
                                   item.replace(pane_id, "w1:p1")
                                   .replace(tab_id, "w1:t1")
                                   .replace(terminal_id, "term-1"))))
                    if isinstance(item, dict):
                        return {key: canon(entry) for key, entry in item.items()}
                    if isinstance(item, list):
                        return [canon(entry) for entry in item]
                    return item

                value = cast(dict[str, object], canon(value))
                for key in (
                    "queued_at",
                    "inflight_at",
                    "confirmed_at",
                    "delivery_failed_at",
                    "delivery_blocked_at",
                    "failed_at",
                    "paste_started_at",
                    "paste_written_at",
                    "key_sent_at",
                    "prompt_written_at",
                    "delivery_claimed_at",
                    "reclassified_at",
                    "requeued_at",
                    "stranded_at",
                ):
                    value.pop(key, None)
                # When a barrier first held an item is a clock reading,
                # but its presence is the pending-bound exemption both
                # editions owe, so only the reading is masked.
                if isinstance(value.get("delivery_order_held_at"), (int, float)):
                    value["delivery_order_held_at"] = "<HELD>"
                # The recipient generation token is minted per start (a
                # uuid in one edition, a timestamp-pid in the other), so its
                # marker can never agree across roots; presence and marker
                # shape are the parity claim (#2874).
                token = value.get("recipient_token")
                if isinstance(token, str) and re.fullmatch(r"sha256:[0-9a-f]{12}", token):
                    value["recipient_token"] = "sha256:<TOKEN>"
                if isinstance(value.get("id"), str):
                    value["id"] = _MESSAGE_ID.sub("<MESSAGE_ID>", str(value["id"]))
                if isinstance(value.get("artifact"), str):
                    value["artifact"] = _MESSAGE_ID.sub(
                        "<MESSAGE_ID>", str(value["artifact"])
                    )
            snapshot[_normalize_recovery_text(
                _MESSAGE_ID.sub("<MESSAGE_ID>", relative))] = value
    return snapshot



#: The adapters one paired interactive Python `start` creates, and
#: so the only paired rows its deliberate-unowned marker may stand
#: on. Adopt, headless, cloud and turn-runner rows all name
#: something else, though Python's own turn-runner start stamps
#: the same marker outside any paired row.
_START_ADAPTERS = frozenset({"herdr", "herdr-pane", "herdr-relay"})


def _row_adapter(row: dict[str, object]) -> object:
    """One record row's adapter, flat or nested under its launch."""
    launch = row.get("launch")
    return row.get("adapter", launch.get("adapter") if isinstance(launch, dict) else None)

def _agent_row(value: object) -> bool:
    """One record row a start, list, status, or bind prints, flat or
    nested: the name, generation, creation, and lifecycle a record
    always carries. A tree annotation or a manage result also names
    `unowned`, as a boolean, and neither is a record row."""
    return (isinstance(value, dict)
            and all(isinstance(value.get(key), str)
                    for key in ("name", "token", "lifecycle"))
            and isinstance(value.get("created_at"), (int, float))
            and not isinstance(value.get("created_at"), bool))


def _intended_unowned(python: object, rust: object,
                      same_edition: bool = False) -> tuple[object, object] | None:
    """The one coordination difference a paired comparison allows,
    asserted here rather than normalised away, or `None` when a row
    carries a marker this harness never arranged.

    Every caller in this harness is unproved — no record pins an
    ancestor of the CLI it spawns, no fixture seeds an `unowned`
    marker (the clones pop it), and no start turns edges off on
    purpose, by flag or by profile. In exactly that case the
    editions differ on purpose: Python records no manager edge, so
    its start stamps the deliberate-unowned marker and every later
    row of that lane carries it, while an unproved Rust caller
    chose nothing and stamps nothing. So a Python record row may
    carry that marker and nothing else — the exact schema, an
    unproved proof, the `no-edges` reason, and a stamp no later
    than the record's own creation, with no extra keys — beside a
    Rust row carrying none. Normalising the key away in
    `_normalize` would also hide a marker Rust shouldn't have
    written, which is why any Rust marker here diverges, as does a
    Python one of another shape.

    A same-edition pair (the hermetic tests run Python on both
    sides) gets no such allowance, because there is no Rust side
    for a marker to be absent from. Both rows must carry the
    marker or neither may, each one still has to be exactly the
    shape and adapter above, and only the stamp is zeroed, so the
    schema, proof and reason compare exactly like everything else.

    Shape alone wasn't enough, because an adopted lane could carry
    exactly that shape and Python must never stamp one: adopt
    recovers a live pane, warns about the cap instead of refusing it, and offers no
    `--no-edges` to choose. The row itself carries the provenance
    that tells them apart, so this asks for it rather than for a
    list of names a group would have to keep current. Only the
    adapters a Python start creates may carry the marker, in both
    rows alike — `herdr`, `herdr-pane` and `herdr-relay`, read from
    the flat field or a nested row's launch — which rules out every
    adopted lane (`herdr-foreign`, `tmux-foreign`), every headless,
    cloud and turn-runner row, and a row naming no adapter at all.
    One laundering stays out of reach here and is worth naming: a
    marker wrongly stamped at adopt would ride into that lane's
    revive, whose candidate is owned and says `herdr`, so the
    adopt row itself is where this catches it. A fixture that wants
    a seeded or deliberately un-owned lane compared across
    editions has to state its own difference rather than widen
    this one."""
    if isinstance(python, list) and isinstance(rust, list) \
            and len(python) == len(rust):
        pairs = [_intended_unowned(left, right, same_edition)
                 for left, right in zip(python, rust, strict=True)]
        if any(pair is None for pair in pairs):
            return None
        checked = [pair for pair in pairs if pair is not None]
        return [pair[0] for pair in checked], [pair[1] for pair in checked]
    if not isinstance(python, dict) or not isinstance(rust, dict):
        return python, rust
    if (_agent_row(python) or _agent_row(rust)) \
            and ("unowned" in python or "unowned" in rust):
        if not _agent_row(python) or not _agent_row(rust):
            return None
        # Across editions a Rust marker always diverges; on one
        # edition both sides, presence itself has to agree.
        if ("unowned" in python) != ("unowned" in rust) and same_edition:
            return None
        if "unowned" in rust and not same_edition:
            return None
        adapter = _row_adapter(python)
        if adapter not in _START_ADAPTERS or _row_adapter(rust) != adapter:
            return None

        def start_marker(row: dict[str, object]) -> dict[str, object] | None:
            marker = row.get("unowned")
            at = marker.get("unowned_at") if isinstance(marker, dict) else None
            if not (isinstance(marker, dict)
                    and set(marker) == {"schema", "unowned_at", "proof", "reason"}
                    and marker.get("schema") == "agentctl-unowned/v1"
                    and marker.get("proof") == {"kind": "unproved"}
                    and marker.get("reason") == "no-edges"
                    and isinstance(at, (int, float)) and not isinstance(at, bool)
                    and 0 < at <= cast(float, row["created_at"])):
                return None
            return marker

        if same_edition:
            markers = [start_marker(cast("dict[str, object]", row))
                       for row in (python, rust)]
            if any(marker is None for marker in markers):
                return None
            python, rust = [
                {**row, "unowned": {**cast("dict[str, object]", marker),
                                    "unowned_at": 0}}
                for row, marker in zip((python, rust), markers, strict=True)]
        else:
            if start_marker(cast("dict[str, object]", python)) is None:
                return None
            python = {key: value for key, value in python.items()
                      if key != "unowned"}
    left, right = dict(python), dict(rust)
    for key in set(left) & set(right):
        pair = _intended_unowned(left[key], right[key], same_edition)
        if pair is None:
            return None
        left[key], right[key] = pair
    return left, right


def _revive_document(path: Path) -> dict[str, object]:
    value: object = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise AssertionError(f"recovery fixture is not an object: {path.name}")
    return {str(key): item for key, item in value.items()}


#: The record fields a Rust revive-debt amendment may change, and no
#: others. `rejudge_carried` drops a finished stamp and settles the
#: carried edge, which is `managed_by` and `unowned` and never the
#: `created_by` provenance beside them; the one record writer then
#: stamps the launch schema, and a slotted headless lane's wrapper
#: schema, on the way out. A candidate here is interactive and its
#: spec already carries the current schema, so those two stamps are
#: named for the writer's sake rather than because this fixture
#: expects either to move.
_AMENDMENT_FIELDS = frozenset({"managed_by", "unowned", "finished"})
_AMENDMENT_STAMPS = {"launch_spec": "schema", "headless": "schema"}


def _amendment_drift(candidate: dict[str, object], final: dict[str, object]) -> list[str]:
    """Every path where `final` differs from `candidate` outside the
    fields a revive-debt amendment owns, types included.

    Rust writes its debt at the journal unlink and then amends the
    published record with an unconditional save, so a Python-made
    candidate can't survive Rust completion byte for byte, and
    asking for that rested the whole group on two serializers
    agreeing about a record neither wrote alone. They mostly would
    — both sort keys, both skip the same unset fields, and both
    read floats as the nearest double — but Python escapes
    non-ASCII where serde writes it, and the two spell exponents
    differently, so byte identity was never the contract worth
    pinning. What interop has to prove is narrower and stronger
    where it counts: the candidate's identity, policy, task and
    unknown metadata come back exactly as the producer wrote them,
    and the amendment touches only its own fields. Types are
    compared as well as values, because `1` and `1.0` are equal in
    Python and aren't the same record.
    """
    drift: list[str] = []

    def compare(path: str, before: object, after: object) -> None:
        if type(before) is not type(after):
            drift.append(path)
        elif isinstance(before, dict) and isinstance(after, dict):
            for key in sorted(set(before) | set(after), key=str):
                if key not in before or key not in after:
                    drift.append(f"{path}.{key}" if path else str(key))
                else:
                    compare(f"{path}.{key}" if path else str(key), before[key], after[key])
        elif isinstance(before, list) and isinstance(after, list):
            if len(before) != len(after):
                drift.append(path)
            else:
                for index, (left, right) in enumerate(zip(before, after, strict=True)):
                    compare(f"{path}[{index}]", left, right)
        elif before != after:
            drift.append(path)

    for key in sorted(set(candidate) | set(final)):
        if key in _AMENDMENT_FIELDS:
            continue
        if key not in candidate or key not in final:
            drift.append(key)
            continue
        before, after = candidate[key], final[key]
        stamp = _AMENDMENT_STAMPS.get(key)
        if stamp is not None and isinstance(before, dict) and isinstance(after, dict):
            before = {name: value for name, value in before.items() if name != stamp}
            after = {name: value for name, value in after.items() if name != stamp}
        compare(key, before, after)
    return drift

def _revive_tree(path: Path) -> dict[str, tuple[int, int, int, bytes | None]]:
    """Capture all entries, including binding, lock, audit and quarantine artifacts."""
    if not path.exists():
        return {}
    result: dict[str, tuple[int, int, int, bytes | None]] = {}
    for entry in (path, *sorted(path.rglob("*"))):
        metadata = entry.lstat()
        if not stat.S_ISREG(metadata.st_mode) and not stat.S_ISDIR(metadata.st_mode):
            raise AssertionError("recovery fixture must contain only regular files and directories")
        result[entry.relative_to(path).as_posix()] = (
            metadata.st_dev, metadata.st_ino, stat.S_IMODE(metadata.st_mode),
            entry.read_bytes() if stat.S_ISREG(metadata.st_mode) else None,
        )
    return result


def _revive_old_pane(root: Path) -> str:
    """The revive fixture's old pane: the first tab allocated over the seeded shell pane."""
    pane_id, _terminal_id = _fixture_identity(root)
    try:
        return f"w1:p{int(pane_id.rsplit('p', 1)[1]) + 1}"
    except (IndexError, ValueError):
        return "w1:p1"


def _revive_new_pane(root: Path) -> str:
    """The revive fixture's replacement pane: the second allocated tab."""
    pane_id, _terminal_id = _fixture_identity(root)
    try:
        return f"w1:p{int(pane_id.rsplit('p', 1)[1]) + 2}"
    except (IndexError, ValueError):
        return "w1:p2"


def _revive_pane_state(root: Path, values: Mapping[str, object]) -> None:
    state = _state(root)
    panes = state.get("revive_panes")
    old_pane = _revive_old_pane(root)
    if not isinstance(panes, dict) or not isinstance(panes.get(old_pane), dict):
        raise AssertionError("recovery fixture has no old pane")
    panes[old_pane].update(values)
    (root / "state.json").write_text(json.dumps(state, sort_keys=True), encoding="utf-8")


def _revive_dry_run(
    harness: Harness, report: Report, root: Path, command: Sequence[str],
    label: str, *, batch: bool, action: str,
) -> None:
    before = _revive_tree(root / "registry")
    initial_state = _state(root)
    effect_keys = ("revive_launch_count", "revive_tabs_created", "closed_panes", "revive_input_calls")
    arguments = ("revive", "--all" if batch else "worker", "--dry-run",
                 "--registry", "<ROOT>/registry", *FIXTURE_HERDR)
    outcome = harness._invoke_one(command, root, arguments)
    try:
        value: object = json.loads(outcome.stdout)
    except ValueError:
        value = None
    plans = value.get("agents") if isinstance(value, dict) and batch else [value]
    report.require(
        label + "/plan",
        outcome.returncode == 0 and isinstance(plans, list) and len(plans) == 1
        and isinstance(plans[0], dict) and plans[0].get("action") == action,
        f"expected one {action} plan: {outcome!r}",
    )
    after = _state(root)
    report.require(
        label + "/immutable",
        _revive_tree(root / "registry") == before
        and all(after.get(key) == initial_state.get(key) for key in effect_keys),
        "dry-run changed a record, queue, directory identity, runtime or presentation",
    )


# The drain and restart shapes a restart case has to pin, decided
# rather than left for that case to discover. Two were plain parity
# bugs and now match: every drain outcome uses the stable lowercase
# spelling both queue packages share (`pending`, never Rust's enum
# debug form `Pending`), and a restart result carries
# `queued_pending` beside `queued_delivered` in both editions, so
# the carried work still waiting isn't Python-only knowledge. The
# other two differ on purpose, and the case should assert each
# edition's own answer beside the fields they share. A restart's
# `drain` is the drain that operation ran: Rust's revive wrapper
# types the carried work first and its restart drain then delivers
# only what landed in the window, while Python runs one producer,
# so a clean Python restart names the carried id in
# `drain.delivered` where Rust's second drain doesn't.
# `queued_delivered` is the shared carried answer, and inventing a
# second Python drain to empty the first one's report wouldn't make
# either result truer. Damage splits the document for a plainer
# reason: Rust refuses the restart and keeps its journal for a
# rerun, while Python writes no restart journal, so its result is
# the only record of the error, the pending work and the recovery.
# Both exit 75, though, since a caller reading only the exit code
# shouldn't get a kinder answer from the edition with no journal. A
# brief on its own belongs on the same case list: both wrappers
# drain for it, and the Python suite covers it until this harness
# can stand a published replace journal up in both directions.
def _revive_interop(harness: Harness, report: Report) -> None:
    """Recover each edition's producer bytes through the other canonical CLI."""
    common = ("--registry", "<ROOT>/registry", *FIXTURE_HERDR)
    expected_arguments = [
        "resume", "session-1", "--no-alt-screen", "--model", "recovery-model",
        "--config", "model_reasoning_effort=high", "--sandbox", "read-only", "--yolo",
    ]
    directions = (
        ("python-to-rust", harness.python, harness.rust),
        ("rust-to-python", harness.rust, harness.python),
    )
    for direction, producer, consumer in directions:
        for phase in ("ready", "published"):
            label = f"primary/revive/{direction}/{phase}"
            processes: list[subprocess.Popen[bytes]] = []
            try:
                for _ in range(2):
                    processes.append(subprocess.Popen(
                        ["/bin/sleep", "600"], stdin=subprocess.DEVNULL,
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                        start_new_session=True,
                    ))
                old_process, new_process = processes
                case = harness.case(label, {
                    "revive_mode": True, "input_expect": True,
                    "revive_harness_pids": [old_process.pid, new_process.pid],
                })
                root = case.python_root if producer == harness.python else case.rust_root
                init_case_repository(root)
                (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
                configuration = root / ".agentctl"
                configuration.mkdir(mode=0o700)
                profile = configuration / "profiles.json"
                profile.write_text(json.dumps({
                    "schema": "agentctl-profiles/v1", "profiles": {"recovery": {
                        "harness": "codex", "mode": "interactive", "model": "recovery-model",
                        "reasoning_effort": "high", "argv": ["--sandbox", "read-only", "--yolo"], "env": {},
                    }},
                }), encoding="utf-8")
                profile.chmod(0o600)
                started = harness._invoke_one(producer, root, (
                    "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
                    "--profile", "recovery", *common,
                ))
                report.require(label + "/start", started.returncode == 0,
                               f"producer failed to create the original record: {started!r}")
                record_path = root / "registry/agents/worker/agent.json"
                if started.returncode != 0 or not record_path.exists():
                    continue
                record = _revive_document(record_path)
                identity = record.get("harness_identity")
                report.require(
                    label + "/kernel-anchor",
                    isinstance(identity, dict) and identity.get("pid") == old_process.pid
                    and old_process.poll() is None and new_process.pid != old_process.pid,
                    "original harness was not pinned to the separate live fixture child",
                )
                _revive_pane_state(root, {"status": "working", "screen": "unrecognized terminal layout\n"})
                queued = harness._invoke_one(producer, root, (
                    "send", "worker", "old queued instruction", "--message-id", "pending-work",
                    "--ready-timeout", "0", *common,
                ))
                queue = root / "registry/agents/worker/queue"
                report.require(
                    label + "/queued-before-death",
                    queued.returncode == 75 and (queue / "inbox/pending-work.json").is_file()
                    and not _state(root).get("revive_input_calls"),
                    f"busy target did not retain the safe pending prompt: {queued!r}",
                )
                if queued.returncode != 75 or not queue.exists():
                    continue
                artifacts = {
                    # Both documents name their message, the way every
                    # queue writer does: an id-less archived file is
                    # damage the strict carry refuses by name (#3437),
                    # and its own cases live in the Python suite.
                    "inflight/interrupted.json": b'{"id":"interrupted","text":"uncertain inflight instruction"}\n',
                    "failed/uncertain.json": b'{"id":"uncertain","possibly_submitted":true,"text":"never replay"}\n',
                    "quarantine/raw.json.error": b"opaque quarantine evidence\x00\xff\n",
                    ".queue-audit": b"keep all private queue artifacts\n",
                }
                for relative, content in artifacts.items():
                    artifact = queue / relative
                    artifact.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                    artifact.write_bytes(content)
                    artifact.chmod(0o600)
                # Fixed values expose lossy JSON float parsing instead of relying
                # on the wall clock to happen to produce a sensitive timestamp.
                record.update({"created_at": 1791594983.6648757,
                               "goal": "finish the recorded task", "paused": True,
                               "recovery_note": {"task": "last recorded instruction",
                                   "numeric": {"precise_number": 1791594983.6648757,
                                               "values": [1.2345678901234567, -1791594983.6648757]}}})
                record_path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
                old_bytes = record_path.read_bytes()
                old_queue = _revive_tree(queue)
                old_directory = record_path.parent.stat()
                _revive_dry_run(harness, report, root, consumer, label + "/live-dry-run",
                                batch=False, action="skip")
                old_process.kill()
                old_process.wait(timeout=5)
                report.require(label + "/actual-harness-death", old_process.returncode == -9,
                               "the fixture did not kill and reap its original pinned harness")
                _revive_pane_state(root, {
                    "empty_shell": True, "terminal_id": "restored-old-terminal", "label": "",
                })
                _revive_dry_run(harness, report, root, producer, label + "/dead-dry-run",
                                batch=False, action="revive")
                _revive_dry_run(harness, report, root, consumer, label + "/all-dry-run",
                                batch=True, action="revive")
                state = _state(root)
                state["revive_fail_old_read_once" if phase == "ready"
                      else "revive_fail_old_close_once"] = True
                (root / "state.json").write_text(json.dumps(state, sort_keys=True), encoding="utf-8")
                old_token = record.get("token")
                if not isinstance(old_token, str):
                    raise AssertionError("producer record has no generation token")
                interrupted = harness._invoke_one(producer, root, (
                    "revive", "worker", "--expected-token", old_token, *common,
                ))
                journal_path = root / "registry/.revives" / f"{old_token}.json"
                report.require(
                    label + "/interruption", interrupted.returncode == 75 and journal_path.is_file(),
                    f"producer did not retain a recovery journal after interruption: {interrupted!r}",
                )
                if not journal_path.is_file():
                    continue
                journal = _revive_document(journal_path)
                report.require(label + "/durable-phase", journal.get("phase") == phase,
                               f"expected {phase} journal, got {journal.get('phase')!r}")
                operation = journal_path.parent / old_token
                archive = root / "registry/archive" / f"worker-{old_token}"
                candidate_path = operation / "new/agent.json" if phase == "ready" else record_path
                if not candidate_path.is_file():
                    report.require(label + "/candidate-present", False,
                                   "interruption lost the staged or published candidate")
                    continue
                ready_bytes = candidate_path.read_bytes()
                candidate = _revive_document(candidate_path)
                stopped_bytes = (operation / "stopped.json").read_bytes()
                expected_stopped = {**record, "lifecycle": "stopped"}
                report.require(
                    label + "/stopped-only-lifecycle",
                    json.loads(stopped_bytes) == expected_stopped,
                    "prepared stopped record changed original metadata beyond its lifecycle",
                )
                report.require(
                    label + "/candidate-unknown-numeric-metadata",
                    candidate.get("recovery_note") == record.get("recovery_note"),
                    "candidate changed the saved task or nested unknown numeric metadata",
                )
                report.require(
                    label + "/producer-byte-digests",
                    journal.get("schema") == "agentctl-revive/v1"
                    and journal.get("old_record_sha256") == hashlib.sha256(old_bytes).hexdigest()
                    and journal.get("ready_record_sha256") == hashlib.sha256(ready_bytes).hexdigest()
                    and journal.get("stopped_record_sha256") == hashlib.sha256(stopped_bytes).hexdigest()
                    and journal.get("old_directory_device") == old_directory.st_dev
                    and journal.get("old_directory_inode") == old_directory.st_ino,
                    "journal hashes or directory anchors do not cover the actual producer bytes",
                )
                report.require(
                    label + "/fresh-candidate",
                    candidate.get("token") == journal.get("new_token") != old_token
                    and candidate.get("pane_id") == _revive_new_pane(root)
                    and candidate.get("terminal_id") == "term-" + _revive_new_pane(root).rsplit("p", 1)[1]
                    and _state(root).get("revive_launch_count") == 2
                    and new_process.poll() is None,
                    "recovery reused the old generation or failed to pin a separate replacement",
                )
                if phase == "ready":
                    report.require(label + "/old-preserved-before-publication",
                                   record_path.read_bytes() == old_bytes and not archive.exists()
                                   and _revive_tree(queue) == old_queue,
                                   "producer retired the old generation before its candidate was publishable")
                else:
                    report.require(label + "/old-archived-before-cleanup",
                                   archive.is_dir() and not (operation / "new").exists(),
                                   "published interruption did not preserve both generation directories")
                    new_process.kill()
                    new_process.wait(timeout=5)
                    report.require(label + "/published-candidate-dead", new_process.returncode == -9,
                                   "the published replacement was not actually killed before cleanup")
                _revive_dry_run(harness, report, root, consumer, label + "/pending-dry-run",
                                batch=False, action="recover")
                recovery_arguments = (("revive", "--all", *common) if phase == "published"
                                      else ("revive", "worker", "--expected-token",
                                            _printed_token(old_token),
                                            *common))
                recovered = harness._invoke_one(consumer, root, recovery_arguments)
                try:
                    result: object = json.loads(recovered.stdout)
                except ValueError:
                    result = None
                if phase == "published":
                    report.require(
                        label + "/batch-completion",
                        isinstance(result, dict) and result.get("dry_run") is False
                        and result.get("revived") == 1 and result.get("blocked") == 0,
                        f"batch did not complete the pending old generation: {recovered!r}",
                    )
                    agents = result.get("agents") if isinstance(result, dict) else None
                    result = agents[0] if isinstance(agents, list) and len(agents) == 1 else None
                report.require(
                    label + "/cross-edition-completion",
                    recovered.returncode == 0 and isinstance(result, dict)
                    and result.get("revived") is True
                    and result.get("previous_token") == _printed_token(old_token)
                    and result.get("tab_closed") is True,
                    f"other edition could not complete the saved transaction: {recovered!r}",
                )
                final_state = _state(root)
                launches = final_state.get("revive_launch_arguments")
                # This scenario's record is paused, so the automated drain correctly
                # leaves the carried prompt pending: it is never typed into a paused
                # pane and never archived (#1413).
                report.require(
                    label + "/no-relaunch",
                    final_state.get("revive_launch_count") == 2
                    and isinstance(launches, list) and len(launches) == 2
                    and launches[-1] == expected_arguments
                    and isinstance(result, dict)
                    and result.get("queued_pending") == ["pending-work"],
                    "recovery relaunched a candidate, changed its recorded policy, or did not "
                    "keep the prompt queued before death pending with its own id (#1413)",
                )
                # The paused drain itself, whole and in both
                # directions: the ready phase completes through a
                # bare revive and the published one through a
                # `revive --all` row, so one exact shape here pins
                # both callers in both editions. Asserting only
                # `queued_pending` let an edition skip its drain
                # producer entirely and still pass. Work carries
                # in this fixture, though. The paused empty shape,
                # a brief on its own, a carried v2 document
                # nobody can load and a queue damaged between the
                # carry and the drain live in the Python suite,
                # because this harness can't land damage in that
                # window or stand a published replace journal up
                # in both directions, and no restart case stands
                # here at all yet.
                report.require(
                    label + "/paused-queued-drain",
                    isinstance(result, dict)
                    and result.get("queued_drain") == {
                        "delivered": [], "pending": ["pending-work"],
                        "outcome": "paused",
                        "detail": "the agent is paused, so nothing drained; "
                                  "the queue waits, ordered, until it resumes",
                    }
                    and "queued_drain_error" not in result
                    and result.get("queued_delivered") == [],
                    f"the paused revive didn't report the shared drain shape: {result!r}",
                )
                report.require(
                    label + "/exact-stale-pane-cleanup",
                    final_state.get("closed_panes") == [_revive_old_pane(root)]
                    and not journal_path.exists() and not (operation / "new").exists(),
                    "cleanup closed another generation or retained a completed journal",
                )
                report.require(
                    label + "/complete-archive",
                    archive.is_dir() and (archive / "agent.json").read_bytes() == stopped_bytes
                    and _revive_tree(archive / "queue") == old_queue
                    and (archive / "output.json").is_file()
                    and _revive_document(archive / "output.json").get("text") == "preserved old terminal output\n",
                    "archive omitted or rewrote producer bytes, output, queue, binding or quarantine artifacts",
                )
                # The two directions owe different things, and each is
                # asserted for what it actually is. Python writes no
                # debt and rewrites no candidate, so a Rust-made
                # candidate still has to survive it byte for byte.
                # Rust owes the tree an amendment: it writes the debt
                # at the unlink, rejudges the carried edge once the
                # journal is gone, and saves the record whether or
                # not the judgement moved anything. This lane's
                # marker is the deliberate-unowned one its Python
                # start stamped, with no manager and no coordinator
                # to count under, so the amendment should keep it
                # word for word and change nothing else at all.
                final = _revive_document(record_path)
                if direction == "python-to-rust":
                    outcome = result.get("revive_debt") if isinstance(result, dict) else None
                    debt = outcome.get("debt") if isinstance(outcome, dict) else None
                    amendment = outcome.get("amendment") if isinstance(outcome, dict) else None
                    debts = root / "registry/.revive-debts"
                    report.require(
                        label + "/debt-amended",
                        isinstance(outcome, dict) and outcome.get("outcome") == "amended"
                        and outcome.get("name") == "worker"
                        and isinstance(debt, dict) and debt.get("name") == "worker"
                        and debt.get("journal") == f"{_printed_token(old_token)}.json"
                        and debt.get("published_token") == _printed_token(str(candidate.get("token")))
                        and debt.get("archive_identity") == _printed_token(old_token)
                        and debt.get("old_tokens") == [_printed_token(old_token)]
                        and isinstance(debt.get("owed_at"), (int, float))
                        and not isinstance(debt.get("owed_at"), bool) and debt["owed_at"] > 0
                        and amendment == {
                            "designation": "unchanged", "departures_cleared": [],
                            "edge": {"outcome": "unowned", "manager": None, "warnings": []},
                        }
                        and isinstance(result, dict) and "revive_debt_standing" not in result
                        and debts.is_dir() and not list(debts.glob("*.json")),
                        f"Rust didn't write and amend exactly the debt it owed: {result!r}",
                    )
                    preserved = (
                        not _amendment_drift(candidate, final)
                        and final.get("unowned") == candidate.get("unowned")
                        and isinstance(final.get("unowned"), dict)
                        and "managed_by" not in final and "finished" not in final
                        and cast("dict[str, object]", final.get("launch_spec", {})).get("schema")
                        == cast("dict[str, object]", candidate.get("launch_spec", {})).get("schema")
                    )
                    drift = _amendment_drift(candidate, final)
                else:
                    preserved = record_path.read_bytes() == ready_bytes
                    drift = []
                report.require(
                    label + "/published-byte-and-task-preservation",
                    preserved
                    and candidate.get("profile") == "recovery" and candidate.get("model") == "recovery-model"
                    and candidate.get("cwd") == str(root) and candidate.get("resume") == "session-1"
                    and candidate.get("goal") == "finish the recorded task" and candidate.get("paused") is True
                    and candidate.get("revived_from") == old_token
                    and final.get("token") == candidate.get("token")
                    and final.get("recovery_note") == record.get("recovery_note"),
                    f"the published candidate drifted outside the amendment ({drift!r}), "
                    f"or its saved task or policy changed: {final!r}",
                )
                # The prompt queued before death stays pending with its own id for the
                # paused record (#1413); the in-flight and already-failed prompts stay
                # undelivered and are named in the result and kept in the new queue's
                # failed/ (#899).
                new_queue = record_path.parent / "queue"
                reported = sorted(
                    path.relative_to(new_queue).as_posix()
                    for path in new_queue.rglob("*")
                    if path.is_file() and path.suffix == ".json" and path.name != "target.json"
                ) if new_queue.exists() else []
                rows = result.get("archived_prompts") if isinstance(result, dict) else None
                named = [row.get("id") for row in rows if isinstance(row, dict)] if isinstance(rows, list) else []
                report.require(
                    label + "/archived-prompts-reported",
                    "inbox/pending-work.json" in reported
                    and "failed/interrupted.json" in reported
                    and "failed/uncertain.json" in reported
                    and named == ["uncertain", "interrupted"],
                    f"pending and undelivered old prompts were not reported in the new queue: {reported!r} {named!r}",
                )
            finally:
                for process in processes:
                    if process.poll() is None:
                        process.kill()
                    process.wait(timeout=5)


def _bootstrap(harness: Harness, report: Report) -> None:
    case = harness.case("bootstrap")
    python, rust = harness.invoke(case, ("--version",))
    report.exact("bootstrap/version", python, rust, 0)
    python, rust = harness.invoke(case, ("--userguide",))
    report.exact("bootstrap/userguide", python, rust, 0)
    report.require(
        "bootstrap/userguide-shape",
        "possibly_submitted" in python.stdout and "inflight" in python.stdout,
        f"installed guide omitted recovery contract: {python!r}",
    )
    help_python, help_rust = harness.invoke(case, ("--help",))
    required = (
        "send",
        "drain",
        "status",
        "read",
        "--pane",
        "--session",
        "--queue",
        "--ready-timeout",
        "--working-timeout",
        "--herdr-bin",
    )
    for edition, outcome in (("python", help_python), ("rust", help_rust)):
        report.require(
            f"bootstrap/help/{edition}",
            outcome.returncode == 0
            and outcome.stderr == ""
            and all(value in outcome.stdout for value in required),
            f"help schema incomplete: {outcome!r}",
        )
    for edition, outcome in zip(
        ("python", "rust"), harness.invoke(case, ()), strict=True
    ):
        report.require(
            f"bootstrap/bare/{edition}",
            outcome.returncode == 0 and "send" in outcome.stdout and outcome.stderr == "",
            f"bare invocation is not an orientation: {outcome!r}",
        )


def _status_and_read(harness: Harness, report: Report) -> None:
    case = harness.case("status")
    common = (
        "--herdr-bin",
        "<HERDR>",
        "--pane",
        "w1:p1",
        "--agent",
        "codex",
        "--workspace",
        "project",
        "--cwd",
        "<ROOT>",
    )
    python, rust = harness.invoke(case, ("status", *common, "--queue", "<ROOT>/queue"))
    report.exact("status/exact-pane", python, rust, 0)
    report.require(
        "status/observational",
        not (case.python_root / "queue").exists() and not (case.rust_root / "queue").exists(),
        "status created an absent queue",
    )

    python, rust = harness.invoke(
        case,
        (
            "status",
            "--herdr-bin",
            "<HERDR>",
            "--session-agent",
            "codex",
            "--session",
            "session-1",
            "--queue",
            "<ROOT>/queue",
        ),
    )
    report.exact("status/stable-session", python, rust, 0)

    for root in (case.python_root, case.rust_root):
        state = _state(root)
        state["read_unwrapped"] = ""
        state["read_recent"] = "fallback transcript\n"
        (root / "state.json").write_text(json.dumps(state, sort_keys=True), encoding="utf-8")
    python, rust = harness.invoke(case, ("read", *common, "--lines", "17"))
    report.exact("read/fallback", python, rust, 0)
    report.require(
        "read/fallback-shape",
        python.stdout == "fallback transcript\n",
        f"unexpected transcript: {python!r}",
    )


def _successful_send(harness: Harness, report: Report) -> None:
    case = harness.case("successful-send")
    text = "first line\nsecond 'quoted' line\nthird line"
    success_arguments = (
        "send",
        text,
        "--herdr-bin",
        "<HERDR>",
        "--pane",
        "w1:p1",
        "--queue",
        "<ROOT>/queue",
    )
    python, rust = harness.invoke(case, success_arguments)
    report.exact("send/success", python, rust, 0)
    report.require(
        "send/literal-atomic-text",
        _submitted(case.python_root) == [text]
        and _submitted(case.rust_root) == [text],
        "one implementation changed or split the submitted text",
    )
    typed = [_state(root).get("submitted") for root in (case.python_root, case.rust_root)]
    report.require(
        "send/sender-header",
        all(isinstance(value, list) and len(value) == 1 and isinstance(value[0], str)
            and SENDER_HEADER.match(value[0]) for value in typed)
        and typed[0] == typed[1],
        f"send did not open the prompt with the same sender header: {typed!r}",
    )
    report.require(
        "send/durable-state",
        _queue_snapshot(case.python_root, "queue") == _queue_snapshot(case.rust_root, "queue"),
        "processed queue artifacts differ",
    )


def _pending_and_ambiguous(harness: Harness, report: Report) -> None:
    # An unknown busy renderer must remain safely pending. A recognized Codex
    # working composer is now a positive follow-up delivery path.
    busy = harness.case("pending", {"status": "working", "screen": "unrecognized terminal layout\n"})
    pending_arguments = (
        "send",
        "keep pending",
        "--herdr-bin",
        "<HERDR>",
        "--pane",
        "w1:p1",
        "--queue",
        "<ROOT>/queue",
        "--ready-timeout",
        "0",
    )
    python, rust = harness.invoke(busy, pending_arguments)
    report.exact("send/pending", python, rust, 75)
    report.require(
        "send/pending-state",
        _queue_snapshot(busy.python_root, "queue")
        == _queue_snapshot(busy.rust_root, "queue"),
        "pending queue artifacts differ",
    )
    report.require(
        "send/pending-not-injected",
        _submitted(busy.python_root) == []
        and _submitted(busy.rust_root) == [],
        "busy prompt was injected",
    )

    working = harness.case("working-followup", {"status": "working"})
    python, rust = harness.invoke(working, pending_arguments)
    report.exact("send/working-followup", python, rust, 0)
    report.require("send/working-followup-once",
        _submitted(working.python_root) == ["keep pending"]
        and _submitted(working.rust_root) == ["keep pending"],
        "recognized working Codex did not accept exactly one follow-up")

    ambiguous = harness.case("ambiguous", {"run_mode": "fail"})
    ambiguous_arguments = (
        "send",
        "only once",
        "--herdr-bin",
        "<HERDR>",
        "--pane",
        "w1:p1",
        "--queue",
        "<ROOT>/queue",
    )
    python, rust = harness.invoke(ambiguous, ambiguous_arguments)
    # The fixture submits the prompt, then loses the transport: the prompt
    # is newly above the composer beyond the pre-typing baseline, so the
    # baseline-aware screen transcript-region proof (#2874/#2875) proves
    # it taken in both editions. Delivered is the truthful definite state;
    # possibly_submitted would claim an ambiguity the screen resolves.
    report.exact("send/transport-lost-after-write", python, rust, 0)
    report.require(
        "send/transport-lost-after-write-once",
        _submitted(ambiguous.python_root) == ["only once"]
        and _submitted(ambiguous.rust_root) == ["only once"],
        "ambiguous prompt was not attempted exactly once",
    )
    report.require(
        "send/transport-lost-after-write-state",
        _queue_snapshot(ambiguous.python_root, "queue")
        == _queue_snapshot(ambiguous.rust_root, "queue")
        and any(key.startswith("processed/")
                for key in _queue_snapshot(ambiguous.python_root, "queue")),
        "processed queue artifacts differ",
    )

    # The same prompt text already above the composer from an earlier send
    # must not prove a second send whose transport is lost before its
    # submission lands: the pre-typing baseline (#2874/#2875) keeps the
    # old copy from vouching for the new delivery.
    repeat = harness.case("repeat-text")
    repeat_arguments = (
        "send",
        "repeat me",
        "--herdr-bin",
        "<HERDR>",
        "--pane",
        "w1:p1",
        "--queue",
        "<ROOT>/queue",
    )
    python, rust = harness.invoke(repeat, repeat_arguments)
    report.exact("send/repeat-text-first", python, rust, 0)
    for root in (repeat.python_root, repeat.rust_root):
        state = _state(root)
        state["run_mode"] = "fail-clear"
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
    python, rust = harness.invoke(repeat, repeat_arguments)
    report.exact("send/repeat-text-not-proven", python, rust, 76)
    report.require(
        "send/repeat-text-once",
        _submitted(repeat.python_root) == ["repeat me"]
        and _submitted(repeat.rust_root) == ["repeat me"],
        "repeat prompt was submitted more than once",
    )
    report.require(
        "send/repeat-text-state",
        _queue_snapshot(repeat.python_root, "queue")
        == _queue_snapshot(repeat.rust_root, "queue"),
        "repeat-text queue artifacts differ",
    )


def _adversarial_queue(harness: Harness, report: Report) -> None:
    case = harness.case("malformed-head")
    for root in (case.python_root, case.rust_root):
        inbox = root / "queue" / "inbox"
        inbox.mkdir(parents=True, mode=0o700)
        (inbox / "000000000001.json").write_bytes(b"{not json\n")
        (inbox / "000000000002.json").write_text(
            '{"id":"good","text":"deliver after poison"}\n', encoding="utf-8"
        )
    arguments = (
        "drain",
        "--herdr-bin",
        "<HERDR>",
        "--pane",
        "w1:p1",
        "--queue",
        "<ROOT>/queue",
    )
    python, rust = harness.invoke(case, arguments)
    report.exact("queue/malformed-head", python, rust, 76)
    report.require(
        "queue/malformed-raw-preserved",
        (case.python_root / "queue/failed/000000000001.json").read_bytes()
        == (case.rust_root / "queue/failed/000000000001.json").read_bytes()
        == b"{not json\n",
        "malformed bytes were changed",
    )

    contradiction = harness.case("contradictory-target")
    python, rust = harness.invoke(
        contradiction,
        (
            "status",
            "--herdr-bin",
            "<HERDR>",
            "--pane",
            "wrong:pane",
            "--session-agent",
            "codex",
            "--session",
            "session-1",
        ),
    )
    report.require(
        "target/pane-session-contradiction",
        python.returncode == rust.returncode == 75
        and "expected exact pane" in python.stderr
        and "expected exact pane" in rust.stderr,
        f"contradictory identity did not fail closed: python={python!r} rust={rust!r}",
    )

    for label, payload in (
        ("nonfinite-json", b'{"id":"bad","text":NaN}\n'),
        ("boolean-attempts", b'{"id":"bad","text":"prompt","delivery_attempts":true}\n'),
        ("empty-text", b'{"id":"bad","text":""}\n'),
    ):
        invalid = harness.case(label)
        for root in (invalid.python_root, invalid.rust_root):
            inbox = root / "queue/inbox"
            inbox.mkdir(parents=True, mode=0o700)
            (inbox / "bad.json").write_bytes(payload)
        python, rust = harness.invoke(
            invalid,
            (
                "drain",
                "--herdr-bin",
                "<HERDR>",
                "--pane",
                "w1:p1",
                "--queue",
                "<ROOT>/queue",
            ),
        )
        report.exact(f"queue/{label}", python, rust, 76)

    exhausted = harness.case("exhausted-attempts")
    for root in (exhausted.python_root, exhausted.rust_root):
        inbox = root / "queue/inbox"
        inbox.mkdir(parents=True, mode=0o700)
        (inbox / "exhausted.json").write_text(
            '{"id":"exhausted","text":"keep me","delivery_attempts":1}\n',
            encoding="utf-8",
        )
    python, rust = harness.invoke(
        exhausted,
        (
            "drain",
            "--herdr-bin",
            "<HERDR>",
            "--pane",
            "w1:p1",
            "--queue",
            "<ROOT>/queue",
            "--max-attempts",
            "1",
        ),
    )
    report.exact("queue/exhausted-is-pending", python, rust, 75)

    special = harness.case("fifo-artifact")
    for root in (special.python_root, special.rust_root):
        inbox = root / "queue/inbox"
        inbox.mkdir(parents=True, mode=0o700)
        os.mkfifo(inbox / "pipe.json", mode=0o600)
    python, rust = harness.invoke(
        special,
        (
            "drain",
            "--herdr-bin",
            "<HERDR>",
            "--pane",
            "w1:p1",
            "--queue",
            "<ROOT>/queue",
        ),
    )
    report.exact("queue/fifo-does-not-block", python, rust, 76)

    missing = harness.case("missing-target")
    python, rust = harness.invoke(
        missing,
        ("send", "do not strand", "--herdr-bin", "<HERDR>", "--queue", "<ROOT>/queue"),
    )
    report.require(
        "target/missing-no-mutation",
        python.returncode == rust.returncode == 75
        and not (missing.python_root / "queue").exists()
        and not (missing.rust_root / "queue").exists(),
        f"missing target created durable state: python={python!r} rust={rust!r}",
    )

    wrong_workspace = harness.case("wrong-workspace-response", {"workspace_response_id": "w9"})
    python, rust = harness.invoke(
        wrong_workspace,
        (
            "status",
            "--herdr-bin",
            "<HERDR>",
            "--pane",
            "w1:p1",
            "--workspace",
            "project",
        ),
    )
    report.require(
        "target/workspace-response-id",
        python.returncode == rust.returncode == 69
        and "returned workspace" in python.stderr
        and "returned workspace" in rust.stderr,
        f"wrong workspace object was accepted: python={python!r} rust={rust!r}",
    )


def _shared_queue_interop(harness: Harness, report: Report) -> None:
    """Each edition must consume the other edition's binding and pending artifact."""

    for label, producer, consumer in (
        ("python-to-rust", harness.python, harness.rust),
        ("rust-to-python", harness.rust, harness.python),
    ):
        case = harness.case(f"interop-{label}", {"status": "working", "screen": "unrecognized terminal layout\n"})
        root = case.python_root
        pending = harness._invoke_one(
            producer,
            root,
            (
                "send",
                "shared queue prompt",
                "--herdr-bin",
                "<HERDR>",
                "--pane",
                "w1:p1",
                "--queue",
                "<ROOT>/queue",
                "--ready-timeout",
                "0",
            ),
        )
        state = _state(root)
        state["status"] = "idle"
        state.pop("screen", None)
        (root / "state.json").write_text(json.dumps(state, sort_keys=True), encoding="utf-8")
        drained = harness._invoke_one(
            consumer,
            root,
            (
                "drain",
                "--herdr-bin",
                "<HERDR>",
                "--pane",
                "w1:p1",
                "--queue",
                "<ROOT>/queue",
            ),
        )
        binding: object = json.loads((root / "queue/target.json").read_text(encoding="utf-8"))
        report.require(
            f"interop/{label}",
            pending.returncode == 75
            and drained.returncode == 0
            and _submitted(root) == ["shared queue prompt"]
            and isinstance(binding, dict)
            and binding.get("pane_id") == _fixture_identity(root)[0],
            f"shared queue was not interoperable: pending={pending!r} drained={drained!r}",
        )


def _cross_process_serialization(harness: Harness, report: Report) -> None:
    """Mixed target forms and different TMPDIR values still serialize one resolved pane."""

    case = harness.case("cross-process-lock", {"run_mode": "gate"})
    root = case.python_root

    def launch(command: Sequence[str], arguments: Sequence[str], tmpdir: Path) -> subprocess.Popen[str]:
        tmpdir.mkdir(mode=0o700)
        pane_id, terminal_id = _fixture_identity(root)
        tab_id = pane_id.replace(":p", ":t", 1)

        def expand(value: str) -> str:
            value = value.replace("<ROOT>", str(root)).replace("<HERDR>", str(root / "fake-herdr"))
            value = value.replace("<PANE>", pane_id).replace("<TAB>", tab_id)
            value = value.replace("<TERMINAL>", terminal_id)
            if value == "w1:p1":
                return pane_id
            if value == "w1:t1":
                return tab_id
            if value == "term-1":
                return terminal_id
            return value

        expanded = [expand(value) for value in arguments]
        refusal = Harness.refuse_host_cli(root, expanded)
        if refusal is not None:
            raise RuntimeError(f"cross harness host CLI guard: {refusal}")
        environment = with_case_systemctl(
            with_case_git(without_ambient_executables(dict(os.environ)), root), root)
        existing = environment.get("PYTHONPATH", "")
        local = str(REPO_ROOT / "py")
        environment["PYTHONPATH"] = local if not existing else local + os.pathsep + existing
        environment.update(
            {"LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "NO_COLOR": "1", "TMPDIR": str(tmpdir)}
        )
        environment["PATH"] = guarded_path(root, environment.get("PATH"))
        return subprocess.Popen(
            [*command, *expanded],
            cwd=root,
            env=environment,
            stdin=subprocess.DEVNULL,  # as in Harness._invoke_one
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )

    first = launch(
        harness.python,
        (
            "send",
            "from pane",
            "--herdr-bin",
            "<HERDR>",
            "--pane",
            "w1:p1",
            "--queue",
            "<ROOT>/pane-queue",
        ),
        root / "tmp-a",
    )
    second: subprocess.Popen[str] | None = None
    try:
        # Await observed states, with deadlines that only bound failure
        # (#998 shape, #1067 cross-differential-load-aware): the first
        # sender is gated on run-release, so waiting longer for
        # run-entered cannot change the verdict — but proceeding without
        # it (the old silent 5 s lapse) judged an overlap that never
        # happened, and a fixed post-launch sleep read as serialized
        # vacuously whenever load delayed the second start past it.
        deadline = time.monotonic() + TIMEOUT_SECONDS
        while not (root / "run-entered").exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        entered = (root / "run-entered").exists()

        def call_count() -> int:
            calls = _state(root).get("calls", [])
            return len(calls) if isinstance(calls, list) else 0

        calls_before = call_count()
        second = launch(
            harness.rust,
            (
                "send",
                "from session",
                "--herdr-bin",
                "<HERDR>",
                "--session-agent",
                "codex",
                "--session",
                "session-1",
                "--queue",
                "<ROOT>/session-queue",
            ),
            root / "tmp-b",
        )
        # Judged only once the second sender observably attempted the pane
        # (a new fake call or CPU progress) and then either exited or
        # blocked with flat CPU. A missing lock lets it submit and exit,
        # which the submitted check below still catches; a second sender
        # that never starts fails as unobserved, never as serialized.
        deadline = time.monotonic() + TIMEOUT_SECONDS
        attempted = False
        progressed = False
        flat_polls = 0
        cpu_start = _tree_cpu_seconds(second.pid) or 0.0
        last_cpu = cpu_start
        while time.monotonic() < deadline:
            cpu_now = _tree_cpu_seconds(second.pid)
            if call_count() > calls_before or (
                cpu_now is not None and cpu_now > cpu_start + 0.05
            ):
                progressed = True
            if second.poll() is not None:
                attempted = progressed
                break
            if cpu_now is not None:
                if cpu_now <= last_cpu + 0.01:
                    flat_polls += 1
                else:
                    flat_polls = 0
                last_cpu = cpu_now
            if progressed and flat_polls >= 4:
                attempted = True
                break
            time.sleep(0.05)
        serialized = entered and attempted and _submitted(root) == ["from pane"]
        (root / "run-release").write_text("release\n", encoding="utf-8")
        # Process exit is the condition; the timeout only bounds a hang
        # (reported as timed_out), never judges speed (#1249).
        timed_out = False
        try:
            first_out, first_err = first.communicate(timeout=TIMEOUT_SECONDS)
        except subprocess.TimeoutExpired:
            timed_out, first_out, first_err = True, "", "TIMEOUT"
        try:
            second_out, second_err = second.communicate(timeout=TIMEOUT_SECONDS)
        except subprocess.TimeoutExpired:
            timed_out, second_out, second_err = True, "", "TIMEOUT"
        report.require(
            "interop/cross-process-canonical-lock",
            serialized and not timed_out and first.returncode == second.returncode == 0,
            "mixed target forms overlapped (or the overlap was never observed): "
            f"entered={entered} attempted={attempted} timed_out={timed_out} "
            f"state={_state(root)!r} first=({first.returncode},{first_out!r},{first_err!r}) "
            f"second=({second.returncode},{second_out!r},{second_err!r})",
        )
    finally:
        (root / "run-release").touch()
        for process in (first, second):
            if process is not None and process.poll() is None:
                process.kill()
                process.communicate()


def _invalid_cli(harness: Harness, report: Report) -> None:
    case = harness.case("invalid-cli")
    for label, arguments, expected_code in (
        ("unknown-command", ("unknown", *FIXTURE_HERDR), 2),
        ("nan-timeout", ("status", "--ready-timeout", "nan", *FIXTURE_HERDR), 2),
        ("missing-message", ("send", "--herdr-bin", "<HERDR>", "--pane", "w1:p1"), 2),
        ("abbreviated-option", ("status", "--pan", "w1:p1", *FIXTURE_HERDR), 2),
        ("extra-userguide-positionals", ("userguide", "one", "two"), 2),
        ("userguide-invalid-command", ("--userguide", "unknown"), 2),
        ("option-value-stolen-by-help", ("status", "--pane", "--help", *FIXTURE_HERDR), 2),
        ("option-value-stolen-by-version", ("status", "--pane", "--version", *FIXTURE_HERDR), 2),
        ("option-value-stolen-by-option", ("status", "--pane", "--queue", "state", *FIXTURE_HERDR), 2),
        ("attempts-over-bound", ("status", "--max-attempts", "1000001", *FIXTURE_HERDR), 2),
        ("attempts-underscore", ("status", "--max-attempts", "1_0", *FIXTURE_HERDR), 2),
        ("attempts-unicode", ("status", "--max-attempts", "١٢", *FIXTURE_HERDR), 2),
        ("lines-over-bound", ("read", "--lines", "1000001", *FIXTURE_HERDR), 2),
        ("timeout-underscore", ("status", "--ready-timeout", "1_0", *FIXTURE_HERDR), 2),
        ("timeout-unicode", ("status", "--ready-timeout", "١.0", *FIXTURE_HERDR), 2),
    ):
        python, rust = harness.invoke(case, arguments)
        report.require(
            f"cli/{label}",
            python.returncode == rust.returncode == expected_code
            and "traceback" not in (python.stderr + rust.stderr).lower()
            and "panicked" not in (python.stderr + rust.stderr).lower(),
            f"invalid invocation was not a clean usage error: python={python!r} rust={rust!r}",
        )

    python, rust = harness.invoke(case, ("status", "--pane", "", *FIXTURE_HERDR))
    expected = "target needs --pane or a stable session value"
    report.require(
        "cli/empty-exact-pane",
        python.returncode == rust.returncode == 75
        and python.stdout == rust.stdout == ""
        and expected in python.stderr
        and expected in rust.stderr,
        "empty exact pane did not fail target validation before Herdr resolution: "
        f"python={python!r} rust={rust!r}",
    )

    registry = "<ROOT>/legacy state's $literal; directory"
    common = (f"--registry={registry}", "--herdr-bin=<HERDR>")
    for label, arguments in (
        ("missing-name", (*common, "stop")),
        ("unknown-option", (*common, "stop", "worker", "--unrecognized")),
        ("missing-option-value", (*common, "stop", "worker", "--expected-token")),
    ):
        outcomes = harness.invoke(case, arguments)
        report.require(
            f"cli/stop-refusal/{label}",
            all(
                outcome.returncode == 2
                and (recovery := _stop_recovery_arguments(outcome)) is not None
                and recovery[-1] == "doctor"
                and _option_values(recovery, "--registry") == [registry]
                and _option_values(recovery, "--herdr-bin") == ["<ROOT>/fake-herdr"]
                for outcome in outcomes
            ),
            f"legacy syntax refusal lost its reason or selected globals: {outcomes!r}",
        )
    outcomes = harness.invoke(case, (
        "--registry=stop", "--herdr-bin=<HERDR>", "status", "--unrecognized",
    ))
    report.require(
        "cli/non-stop-literal-value",
        all(outcome.returncode == 2 and "Recovery command:" not in outcome.stderr
            for outcome in outcomes),
        f"a literal option value invented stop recovery context: {outcomes!r}",
    )
    report.require(
        "cli/stop-refusal/no-registry-side-effect",
        all(not (root / registry.removeprefix("<ROOT>/")).exists()
            for root in (case.python_root, case.rust_root)),
        "legacy syntax refusal created persistent registry state",
    )


def _managed_lifecycle(harness: Harness, report: Report) -> None:
    """Exercise the same named lifecycle and cross-edition durable registry format."""
    def normalized(value: object) -> object:
        def clean(item: object) -> object:
            if isinstance(item, str):
                # An unknown status carries dead_native_recovery (#3000):
                # its token marker and record digest are this root's own.
                return _normalize_recovery_text(item)
            if isinstance(item, list):
                return [clean(entry) for entry in item]
            if isinstance(item, dict):
                return {
                    # A record's launch_spec.captured_at is its created_at: a clock reading.
                    str(key): ("<TOKEN>" if key == "token"
                               else "<RECORD_SHA256>"
                               if key == "expected_record_sha256" and _record_sha256_shaped(child)
                               else 0 if key in ("created_at", "captured_at")
                               else "<ARCHIVE>" if key == "archive"
                               # Each edition's fixture runs its own harness process: only
                               # its pid and start time differ.
                               else {**child, "pid": "<PID>", "starttime_ticks": "<TICKS>"}
                               if key == "harness_identity" and isinstance(child, dict)
                               else clean(child))
                    for key, child in item.items()
                }
            return item
        return clean(value)

    def agree(python: Outcome, rust: Outcome) -> bool:
        # The canonical differential's marker rule, for the same
        # reason and applied before anything cleans a clock reading
        # away: this CLI starts through the same ManagedAgents, so
        # a Python start here stamps the deliberate-unowned marker
        # and every later row of that lane carries it, while an
        # unproved Rust caller stamps nothing. Comparing the cleaned
        # documents alone would have diverged on every record row
        # in this group, and dropping the key would have hidden a
        # marker either edition shouldn't have written.
        if python.returncode != 0 or rust.returncode != 0:
            return python == rust
        checked = _intended_unowned(json.loads(python.stdout), json.loads(rust.stdout),
                                    harness.same_edition)
        return checked is not None and normalized(checked[0]) == normalized(checked[1])

    for kind in ("codex", "claude"):
        case = harness.case(f"managed-{kind}")
        common: tuple[str, ...] = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry", "--goal-command-json", '["<HERDR>","goal-rpc"]')
        start = ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
                 "--harness", kind, "--model", "selected-model", "--harness-arg=--extra",
                 *(("--resume", "session-1") if kind == "claude" else ()), *common)
        python, rust = harness.invoke(case, start)
        report.require(f"managed/{kind}/start", python.returncode == rust.returncode == 0 and agree(python, rust),
                       f"start diverged: {python!r} {rust!r}")
        if python.returncode or rust.returncode:
            continue
        for command in (("list",), ("status", "--name", "worker"), ("bind-session", "session-1", "--name", "worker"), ("wait", "--name", "worker", "--ready-timeout", "0"),
                        ("goal", "finish the task", "--name", "worker"), ("goal", "--name", "worker"),
                        ("send", "literal\nmessage", "--name", "worker")):
            python, rust = harness.invoke(case, (*command, *common))
            report.require(f"managed/{kind}/{command[0]}", python.returncode == rust.returncode == 0 and agree(python, rust),
                           f"managed command diverged: {python!r} {rust!r}")
        python, rust = harness.invoke(case, ("read", "--name", "worker", *common))
        report.exact(f"managed/{kind}/read", python, rust, 0)
        python, rust = harness.invoke(case, ("stop", "worker", *common))
        report.require(f"managed/{kind}/stop", python.returncode == rust.returncode == 0 and agree(python, rust),
                       f"stop diverged: {python!r} {rust!r}")
        report.require(f"managed/{kind}/literal-launch", _state(case.python_root).get("launch_arguments") == _state(case.rust_root).get("launch_arguments"),
                       "harness arguments differed")

    compatibility_cases = (
        (
            "claude-unstructured-effort",
            ("--harness", "claude", "--harness-arg=--effort=high"),
            ["--effort=high"],
        ),
        (
            "codex-nonoverriding-config",
            (
                "--harness", "codex", "--model", "selected-model",
                "--harness-arg=-c", "--harness-arg=sandbox_mode=read-only",
            ),
            [
                "--no-alt-screen", "--model", "selected-model",
                "-c", "sandbox_mode=read-only",
            ],
        ),
    )
    for label, launch_policy, expected_arguments in compatibility_cases:
        case = harness.case(f"managed-compatibility-{label}")
        common = (
            "--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry",
            "--goal-command-json", '["<HERDR>","goal-rpc"]',
        )
        outcomes = harness.invoke(case, (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            *launch_policy, *common,
        ))
        report.require(
            f"managed/compatibility/{label}",
            all(outcome.returncode == 0 for outcome in outcomes)
            and all(
                (cast(list[object], _state(root).get("launch_arguments"))[2:] if label == "claude-unstructured-effort"
                 else _state(root).get("launch_arguments")) == expected_arguments
                for root in (case.python_root, case.rust_root)
            ),
            f"legacy raw launch policy regressed: {outcomes!r}",
        )

    profile_selectors = (
        ("split-config-profile", ("--harness-arg=-c", "--harness-arg=profile=attacker")),
        ("attached-config-profile", ("--harness-arg=--config=profile=attacker",)),
        ("quoted-config-profile", ('--harness-arg=-c"profile"="attacker"',)),
    )
    for label, raw_arguments in profile_selectors:
        case = harness.case(f"managed-profile-selector-refusal-{label}")
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
        outcomes = harness.invoke(case, (
            "start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1",
            "--harness", "codex", "--model", "structured",
            *raw_arguments, *common,
        ))
        report.require(
            f"managed/profile-selector-refusal/{label}",
            all(
                outcome.returncode == 75 and "raw Codex profile" in outcome.stderr
                for outcome in outcomes
            )
            and all(
                not (root / "registry").exists()
                for root in (case.python_root, case.rust_root)
            ),
            f"indirect Codex profile selector was accepted or allocated state: {outcomes!r}",
        )

    # A record written by Python can be read, messaged and archived by Rust, and vice versa.
    for label, producer, consumer in (("python-rust", harness.python, harness.rust), ("rust-python", harness.rust, harness.python)):
        case = harness.case(f"managed-interop-{label}")
        root = case.python_root
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
        started = harness._invoke_one(producer, root, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
        sent = harness._invoke_one(consumer, root, ("send", "shared registry", "--name", "worker", *common))
        stopped = harness._invoke_one(consumer, root, ("stop", "worker", *common))
        report.require(f"managed/interop/{label}", started.returncode == sent.returncode == stopped.returncode == 0 and _submitted(root) == ["shared registry"],
                       f"registry interop failed: {started!r} {sent!r} {stopped!r}")

    for label, change in (("offline", {"offline": True}), ("busy", {"status": "working", "screen": "unrecognized terminal layout\n"}), ("extra-pane", {"extra_pane": True})):
        case = harness.case(f"managed-{label}")
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
        harness.invoke(case, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
        for root in (case.python_root, case.rust_root):
            state = _state(root)
            state.update(change)
            (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        if label == "extra-pane":
            python, rust = harness.invoke(case, ("stop", "worker", *common))
            report.require("managed/stop-extra-pane", python.returncode == rust.returncode == 75
                           and "ownership changed" in python.stderr and "ownership changed" in rust.stderr,
                           f"unsafe tab close was accepted: {python!r} {rust!r}")
        else:
            python, rust = harness.invoke(case, ("send", "retain this prompt", "--name", "worker", "--ready-timeout", "0", *common))
            report.require(f"managed/{label}-pending", python.returncode == rust.returncode == 75
                           and '"outcome": "pending"' in python.stdout and '"outcome": "pending"' in rust.stdout,
                           f"prompt was not durably retained: {python!r} {rust!r}")
            report.require(f"managed/{label}-durable-state", _queue_snapshot(case.python_root, "registry/agents/worker/queue") == _queue_snapshot(case.rust_root, "registry/agents/worker/queue"),
                           "pending managed queue artifacts differed")
        report.require(f"managed/{label}-no-mutation", _submitted(case.python_root) == []
                       and _submitted(case.rust_root) == []
                       and not _state(case.python_root).get("closed") and not _state(case.rust_root).get("closed"),
                       "failure injected a prompt or closed a tab")

    case = harness.case("managed-failed-launch", {"start_failure": True})
    common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry")
    python, rust = harness.invoke(case, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
    report.require("managed/failed-launch-retained", python.returncode == rust.returncode == 75
                   and (case.python_root / "registry/agents/worker/agent.json").exists()
                   and (case.rust_root / "registry/agents/worker/agent.json").exists()
                   and not _state(case.python_root).get("closed") and not _state(case.rust_root).get("closed"),
                   f"launch failed without inspectable state: {python!r} {rust!r}")
    for root in (case.python_root, case.rust_root):
        state = _state(root)
        state["name"] = "replacement"
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
    python, rust = harness.invoke(case, ("stop", "worker", *common))
    report.require("managed/failed-launch-replacement-preserved", python.returncode == rust.returncode == 69
                   and not _state(case.python_root).get("closed") and not _state(case.rust_root).get("closed"),
                   f"cleanup targeted replacement harness: {python!r} {rust!r}")

    for correct in (True, False):
        objective = "finish this task" if correct else "different objective"
        screen = f"Replace goal?\nNew objective: {objective}\n› 1. Replace current goal  Set the new objective and start it now\n2. Cancel  Keep the current goal\nPress enter to confirm or esc to go back"
        case = harness.case(f"goal-menu-{correct}", {"goal_menu": True, "screen": screen})
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry", "--goal-command-json", '["<HERDR>","goal-rpc"]')
        harness.invoke(case, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
        python, rust = harness.invoke(case, ("goal", "finish this task", "--name", "worker", *common))
        expected = 0 if correct else 76
        report.require(f"managed/goal-replacement-{correct}", python.returncode == rust.returncode == expected
                       and bool(_state(case.python_root).get("confirmed_goal")) == correct
                       and bool(_state(case.rust_root).get("confirmed_goal")) == correct,
                       f"goal menu handling diverged: {python!r} {rust!r}")

    for label, producer, consumer in (("python-rust", harness.python, harness.rust), ("rust-python", harness.rust, harness.python)):
        case = harness.case(f"queued-goal-interop-{label}")
        root = case.python_root
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry", "--goal-command-json", '["<HERDR>","goal-rpc"]')
        started = harness._invoke_one(producer, root, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
        state = _state(root)
        state["status"] = "working"
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        queued = harness._invoke_one(producer, root, ("goal", "finish this task", "--name", "worker", "--ready-timeout", "0", *common))
        state = _state(root)
        state.update({"status": "idle", "goal_menu": True,
                      "screen": "Replace goal?\nNew objective: finish this task\n› 1. Replace current goal  Set the new objective and start it now\n2. Cancel  Keep the current goal\nPress enter to confirm or esc to go back"})
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        drained = harness._invoke_one(consumer, root, ("drain", "--name", "worker", *common))
        goal = harness._invoke_one(consumer, root, ("goal", "--name", "worker", *common))
        report.require(f"managed/queued-goal/{label}", started.returncode == drained.returncode == goal.returncode == 0
                       and queued.returncode == 75 and bool(_state(root).get("confirmed_goal"))
                       and _state(root).get("submitted") == ["/goal finish this task"]
                       and json.loads(goal.stdout).get("delivery") == "delivered",
                       f"queued goal lost durable operation identity: {started!r} {queued!r} {drained!r} {goal!r}")
        state = _state(root)
        state["confirmed_goal"] = False
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        # The drain answered and closed the picker, so this is an idle
        # composer, not a goal menu. Slash-shaped ordinary text is now
        # attributed text in both editions (#2838): it delivers under
        # the sender header, opens no picker and confirms no goal. A
        # bare submission would reopen the fixture's picker.
        raw = harness._invoke_one(consumer, root, ("send", "/goal finish this task", "--name", "worker", *common))
        state = _state(root)
        submitted = state.get("submitted")
        last = submitted[1] if isinstance(submitted, list) and len(submitted) == 2 else None
        report.require(f"managed/raw-goal-not-authorized/{label}", raw.returncode == 0
                       and not state.get("confirmed_goal") and not state.get("picker_open")
                       and isinstance(submitted, list) and submitted[:1] == ["/goal finish this task"]
                       and isinstance(last, str) and bool(SENDER_HEADER.match(last))
                       and last.endswith("\n/goal finish this task"),
                       f"ordinary text incorrectly inherited goal confirmation: {raw!r} {submitted!r}")

    for label, producer, consumer in (("python-rust", harness.python, harness.rust), ("rust-python", harness.rust, harness.python)):
        # #3180: a pending registered goal Codex already holds drains
        # as delivered in either edition, with nothing typed, and the
        # processed proof names the native goal rather than a screen.
        case = harness.case(f"pending-goal-already-held-{label}")
        root = case.python_root
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry", "--goal-command-json", '["<HERDR>","goal-rpc"]')
        started = harness._invoke_one(producer, root, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
        state = _state(root)
        state["status"] = "working"
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        queued = harness._invoke_one(producer, root, ("goal", "finish this task", "--name", "worker", "--ready-timeout", "0", *common))
        state = _state(root)
        state.update({"status": "idle", "native_goal": "finish this task"})
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        drained = harness._invoke_one(consumer, root, ("drain", "--name", "worker", *common))
        processed = list((root / "registry" / "agents" / "worker" / "queue" / "processed").glob("*.json"))
        document = json.loads(processed[0].read_text(encoding="utf-8")) if len(processed) == 1 else {}
        report.require(f"managed/pending-goal-already-held/{label}",
                       started.returncode == drained.returncode == 0 and queued.returncode == 75
                       and not _state(root).get("submitted")
                       and document.get("delivery_proof") == "native_goal"
                       and document.get("delivery_evidence") == "goal unchanged (native active)",
                       f"a goal Codex already held was retyped or misproved: {started!r} {queued!r} {drained!r} {document!r}")

    for label, producer, consumer in (("python-rust", harness.python, harness.rust), ("rust-python", harness.rust, harness.python)):
        # #3180: an ordinary followup passes a goal a working pane
        # holds, in either edition, and the goal stays pending with the
        # head-of-line reason recorded on it.
        case = harness.case(f"followup-passes-held-goal-{label}")
        root = case.python_root
        common = ("--herdr-bin", "<HERDR>", "--registry", "<ROOT>/registry", "--goal-command-json", '["<HERDR>","goal-rpc"]')
        started = harness._invoke_one(producer, root, ("start", "worker", "--cwd", "<ROOT>", "--workspace-id", "w1", *common))
        state = _state(root)
        state["status"] = "working"
        (root / "state.json").write_text(json.dumps(state), encoding="utf-8")
        queued = harness._invoke_one(producer, root, ("goal", "finish this task", "--name", "worker", "--ready-timeout", "0", *common))
        sent = harness._invoke_one(consumer, root, ("send", "meanwhile, check the logs", "--name", "worker", *common))
        submitted = _state(root).get("submitted")
        inbox = list((root / "registry" / "agents" / "worker" / "queue" / "inbox").glob("*.json"))
        document = json.loads(inbox[0].read_text(encoding="utf-8")) if len(inbox) == 1 else {}
        report.require(f"managed/followup-passes-held-goal/{label}",
                       started.returncode == sent.returncode == 0 and queued.returncode == 75
                       and isinstance(submitted, list) and len(submitted) == 1
                       and str(submitted[0]).endswith("meanwhile, check the logs")
                       and document.get("text") == "/goal finish this task"
                       and "head_of_line_slash_held" in str(document.get("delivery_error")),
                       f"a held goal stranded the followup behind it: {started!r} {queued!r} {sent!r} {submitted!r} {document!r}")


def build_report(python_command: Sequence[str], rust_command: Sequence[str]) -> Report:
    """Run the complete black-box differential."""

    report = Report()
    cleaned = _signal_cleaned_tempdir("herdr-agent-cross-")
    with cleaned as temporary:
        harness = Harness(temporary, python_command, rust_command)
        try:
            _bootstrap(harness, report)
            _status_and_read(harness, report)
            _successful_send(harness, report)
            _pending_and_ambiguous(harness, report)
            _adversarial_queue(harness, report)
            _shared_queue_interop(harness, report)
            _cross_process_serialization(harness, report)
            _invalid_cli(harness, report)
            _managed_lifecycle(harness, report)
            harness.require_no_host_cli(report)
        finally:
            harness.close()
        if report.failures:
            cleaned.fail()
    return report


def compare_herdr_agent(python_command: Sequence[str], rust_command: Sequence[str]) -> int:
    """Print the paired report and return a conventional status."""

    report = build_report(python_command, rust_command)
    if report.failures:
        for failure in report.failures:
            print(f"DIVERGENCE [{failure}]")
        print(
            f"cross[herdr-agent]: {len(report.failures)} divergence(s) "
            f"out of {report.checks} paired checks"
        )
        return 1
    print(f"cross[herdr-agent]: OK - {report.checks} paired checks agree")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """Standalone source-tree entry point used for focused development."""

    del argv
    python = [sys.executable, "-m", "agentctl.legacy_cli"]
    launcher = REPO_ROOT / "rs/bin/herdr-agent"
    environment = dict(os.environ)
    environment["AGENT_UTILS_RS_ENSURE_ONLY"] = "1"
    ensured = subprocess.run(
        [str(launcher)],
        cwd=REPO_ROOT,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
        timeout=300,
    )
    if ensured.returncode != 0 or not ensured.stdout.strip():
        print(f"cannot resolve Rust herdr-agent: {ensured.stderr}", file=sys.stderr)
        return 1
    rust = [ensured.stdout.strip()]
    return compare_herdr_agent(python, rust)


if __name__ == "__main__":
    raise SystemExit(main())
