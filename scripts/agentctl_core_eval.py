#!/usr/bin/env python3
"""Clean-environment core eval for agentctl (#3402, design section 8.3).

Section 8.3 says core is agentctl being useful on its own: no wrkslots,
minibeads, GitHub, tick-hub, merge queue or chat, no journal, no hidden
service, and no warnings about tools that aren't there. The one
amendment somebody decided rather than drifted into is the automatic
tab timer's warning on an ordinary start where no ``systemctl``
stands: a visible degraded state beats promised silence, so the eval
names exactly that warning as accepted, in the stderr line and in the
start result's JSON ``detail`` field alike, and still reports any
absent-tool line beyond it, the same words on another command included.
This eval walks
that small product as far as today's binary lets a fake take it, and it
says plainly where the walk stops. That second half matters as much as
the first, because a green checkmark over a fake of our own invention
that bypasses agentctl would prove nothing.

What runs for real, through the binary under test and nothing else:

- Two headless agents, using the same shape the Rust suite already
  trusts (``rs/agentctl/tests/console_pty.rs`` and
  ``headless_turnover.rs``): a fake stream-json ``claude`` on PATH,
  ``start --mode headless --detached``, and the real wrapper, control
  socket, durable queue and event log behind it. The fake holds a turn
  open on a file and another on an interrupt request, so the queued
  prompt and the interrupt don't depend on a wall clock.
- List, status, doctor, send, a prompt queued behind a running turn and
  delivered once when the turn ends, tail, approvals, drain, history,
  ``DONE:`` and ``BLOCKED:`` prose that retires nothing, stop, and
  revive by name resuming the same session.
- Optional features asked for by name in a separate registry, where a
  missing backend must refuse without writing a record at all.
- Registries that real released binaries wrote, kept under
  ``rs/agentctl/testdata/core-eval/``. Today's binary lists, statuses
  and doctors each one in place: the standing lane whose wrapper died
  with a prompt still pending, and the lane an operator stopped after
  it said ``DONE:``. Status carries no assignment field at all, so
  the eval asserts that absence rather than dressing it up as an
  explicit unknown, and the archived lane has to stay stopped and
  revivable instead of becoming finished. No read may demand a
  migration or rewrite a file the old binary wrote.
- An interactive agent on a real tmux server, when the host has tmux:
  the eval links it in only after the absent-tool refusals have run,
  and the same fake ``claude`` on PATH answers as a terminal program
  instead of a stream. Start, list, status, send, read, doctor and
  stop all go through agentctl, and the eval checks the pinned
  process in ``/proc`` to prove the harness that ran is its own fake
  rather than whatever the host has installed. That check is the
  point. Harness resolution used to ignore PATH and ``$HOME`` in
  favour of fixed install locations, so this walk would have launched
  the host's real harness; PATH decides now, with the fixed locations
  as the fallback a unit with a bare PATH depends on.

With ``--mb``, the same eval then enables reporting in place, since
section 8.3 says that's the real sequence. The core tree is judged
first, while it's still core alone, and only then does a minibeads store
arrive in the working directory the agents already used. The roster in
``scripts/suite10_reporting.py`` has to show everything core created as
unknown and unassigned, the captured old registries included, with no
archived lane promoted to finished. A manual revive bypasses typed
dispatch and comes out as a finding, the first assignment is one a
person dispatched and the lane claimed, and a manual stop then succeeds
over that live assignment on core grounds alone, which is the
disagreement reporting exists to show. The journal's own invariants
still hold throughout, because report-only isn't record-anything. No
backfill happens: the journal hasn't got an explicit named verb for it,
so the eval says so rather than dressing an ordinary dispatch up as
one. Without ``--mb`` this half doesn't run and says why, since core
alone is still a product somebody can evaluate in an afternoon.

Three kinds of receipt come out, and they're not interchangeable.
``PASS`` means the eval watched the product do it. ``FINDING`` means
the product did something section 8.3 says core shouldn't do, with the
exact line it printed, or, for the one case a clean environment
can't stage, the code path it read and said so about: where a systemd
user manager does answer, an ordinary headless start still installs
and enables a user unit. ``NOT-COVERED`` means the walk couldn't
reach a part of the spec and names the missing seam, starting with a
stateful fake terminal backend, since interactive core is covered
only where a real tmux happens to be installed.

Ordinary failures still fail: an unexpected exit, a prompt delivered
twice, state outside the registries and the fakes' own files, or a
process left running all exit 1 with the phase and step named. The
default run exits 0 when the map is complete, findings included,
because the findings are the deliverable until somebody fixes them.
``--strict-core`` is the gate section 8.3 eventually wants, and it
exits 1 while any finding or uncovered part remains.

The environment is an allowlist. HOME and every XDG directory are
empty and disposable, the working directory is clean, and PATH holds
the copied binary, the fake harness and symlinks to named system
basics -- never ``/usr/bin``, which would smuggle git, gh, tmux and
systemctl back in. The binary is copied alone into ``dist/`` so it
can't reach siblings by relative path. CI should feed this eval the
distributed artifact; a services snapshot or a build from a checkout
proves the same walk but not the packaging. Two limits deserve saying
out loud. This isn't a network sandbox, since the eval hands the
binary no credentials or proxies and a local fake but doesn't block
syscalls. And process ancestry still shows through ``/proc``, so a
send's sender header may name the harness that launched the eval.

Usage:
    python3 scripts/agentctl_core_eval.py --agentctl /path/to/agentctl
        [--root DIR] [--strict-core] [--old-records DIR] [--mb /path/to/mb]

A default temp root is removed on success and kept, with its path
printed, on failure; ``--root`` always keeps the tree it names.

Capturing a fixture is the same script in its other mode, because
the clean environment and the fake harness are already here and a
second copy of them would drift:

    python3 scripts/agentctl_core_eval.py --agentctl OLD_BINARY
        --root SHORT_DIR --capture-old-record OUT_DIR
        [--snapshot-built-at 2026-12-08T16:05:48Z]

That mode runs the old binary for real, never hand-writes a record,
redacts only tokens, process and host identity and local paths as
text (so formatting, key order and float spellings survive), proves
the parsed shape didn't change, and records every command and
observation in the fixture's manifest. The fixtures' README names
the snapshots this host held and why these three.
"""

from __future__ import annotations

import argparse
import getpass
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path

COMMAND_TIMEOUT_SECONDS = 120
WAIT_TIMEOUT_SECONDS = 180

# The system basics a shell and the wrapper may need, linked one by one.
# A directory on PATH would decide this list for us, and it'd decide wrong.
SYSTEM_BASICS = (
    "bash", "cat", "cp", "date", "env", "false", "id", "kill", "ls",
    "mkdir", "mv", "printf", "pwd", "python3", "rm", "setsid", "sh",
    "sleep", "true", "uname",
)
REQUIRED_BASICS = ("env", "python3", "sh")
# Suite and service tools core must not need. The eval proves each one is
# absent from every PATH directory before it runs anything.
ABSENT_TOOLS = (
    "agentcloudctl", "agentterm", "codex", "gh", "git", "herdr", "mb",
    "minibeads", "muse", "systemctl", "systemd-run", "tick-hub", "tmux",
    "wrkslots",
)
# Phrases that mean an absent tool leaked into an ordinary command.
# Capabilities isn't ordinary here, because asking what's installed is a
# question, and neither is a refusal somebody asked for by name.
AMBIENCE = (
    "cannot run systemctl",
    "systemctl is not installed",
    "cannot run tmux",
    "herdr executable not found",
    "needs a wrkslots executable",
    "no herdr workspace",
    "systemctl --user disable",
)
# The one absent-tool warning an ordinary start may carry, by decision
# rather than by drift (see the header). A start says it twice: as the
# stderr warning, and again as the ``detail`` field of the degraded
# tab-gardening object inside its JSON result, without the prefix. Each
# spelling matches its whole line on its own stream and nothing else,
# so a reworded warning, another key, the same words on list, status
# or adopt, or a second absent-tool line beside it all stay findings.
# Matching phrases instead would accept exactly the drift this eval
# exists to report.
_TAB_TIMER_DETAIL = (
    "tab gardening isn't running cleanly "
    "(systemctl is not installed, so no systemd runner can be probed), "
    "and the automatic timer left the existing runner state alone")
ACCEPTED_TAB_TIMER_WARNING = "agentctl: warning: " + _TAB_TIMER_DETAIL
ACCEPTED_TAB_TIMER_JSON_LINE = f'"detail": "{_TAB_TIMER_DETAIL}",'
REGISTRIES = ("work/.agentctl", "default-registry", "refusal-registry",
              "interactive-registry", "old")
# An old-record fixture as the capture left it and as the eval stages
# it. The placeholder is the only absolute path a fixture may carry;
# staging swaps it for the eval's own root, so a record still points
# at a working directory that exists.
FIXTURE_PLACEHOLDER_ROOT = "/core-eval-fixture"
FIXTURE_HOST = "fixture-host"
OLD_RECORDS_DEFAULT = (Path(__file__).resolve().parents[1]
                       / "rs/agentctl/testdata/core-eval")
# Words that would mean today's binary wants the registry converted
# before it will read it. ``upgrade`` alone isn't one: the layout-2
# marker file says it, and reading that registry is the point.
MIGRATION_PHRASES = ("migrate-layout", "migration", "migrate the",
                     "must be migrated", "unsupported schema",
                     "unrecognized schema", "newer agentctl")
TMUX_SOCKET = "ace-interactive"
EMPTY_DIRS = ("tmp", "xdg-cache", "xdg-config", "xdg-data", "xdg-runtime",
              "xdg-state")
FORBIDDEN_COMPONENTS = frozenset({
    ".minibeads", ".wrkslots.yml", "assignment", "assignments", "chat",
    "journal", "journals", "systemd", "tick-hub", "tracker", "units",
    "wrkslots",
})
BYPASS = "--harness-arg=--permission-mode=bypassPermissions"

FAKE_CLAUDE = '''#!/usr/bin/env python3
"""Fake stream-json claude, after rs/agentctl/tests/console_pty.rs.

HOLD-TURN waits for a release file and HOLD-INTERRUPT waits for the
wrapper's control request, so neither wait is a wall-clock guess.
"""
import json, os, re, sys, threading, time, queue
ROOT = __ROOT__
args = sys.argv[1:]
if "--session-id" in args:
    session = args[args.index("--session-id") + 1]
elif "--resume" in args:
    session = args[args.index("--resume") + 1]
else:
    session = "none"
with open(os.path.join(ROOT, "fakes", "argv.log"), "a") as handle:
    handle.write(json.dumps(args) + "\\n")
config = os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(
    os.environ["HOME"], ".claude")
project = re.sub(r"[^A-Za-z0-9]", "-", os.getcwd())
transcript = os.path.join(config, "projects", project, session + ".jsonl")
inputs = queue.Queue()
def reader():
    for line in sys.stdin:
        try:
            inputs.put(json.loads(line))
        except Exception:
            pass
    inputs.put(None)
threading.Thread(target=reader, daemon=True).start()
def out(value):
    sys.stdout.write(json.dumps(value) + "\\n")
    sys.stdout.flush()
def life(uuid, state):
    out({"type": "command_lifecycle", "command_uuid": uuid, "state": state})
def answer_control(message):
    out({"type": "control_response", "response": {"subtype": "success",
         "request_id": message["request_id"],
         "response": {"still_queued": []}}})
def mark(name):
    open(os.path.join(ROOT, "fakes", name), "w").close()
while True:
    message = inputs.get()
    if message is None:
        break
    if message.get("type") == "control_request":
        answer_control(message)
        continue
    uuid = message["uuid"]
    text = message["message"]["content"]
    if isinstance(text, list):
        text = " ".join(str(part.get("text", "")) if isinstance(part, dict)
                        else str(part) for part in text)
    with open(os.path.join(ROOT, "fakes", "inputs.log"), "a") as log:
        log.write(json.dumps({"session": session, "text": text}) + "\\n")
    life(uuid, "queued")
    life(uuid, "started")
    os.makedirs(os.path.dirname(transcript), exist_ok=True)
    with open(transcript, "a") as handle:
        handle.write(json.dumps({"type": "user", "uuid": uuid}) + "\\n")
    out({"type": "system", "subtype": "init", "claude_code_version": "9.9.9",
         "model": "fake", "permissionMode": "dontAsk",
         "session_id": session, "tools": ["Bash"]})
    if "HOLD-INTERRUPT" in text:
        mark("held-interrupt")
        while True:
            held = inputs.get()
            if held is None:
                sys.exit(0)
            if held.get("type") == "control_request":
                answer_control(held)
                break
    elif "HOLD-TURN" in text:
        mark("held-turn")
        while not os.path.exists(os.path.join(ROOT, "fakes", "release")):
            time.sleep(0.05)
    reply = "echo: " + text
    if "SAY-DONE" in text:
        reply = "DONE: fake says the work is done"
    elif "SAY-BLOCKED" in text:
        reply = "BLOCKED: fake says it is blocked"
    out({"type": "assistant", "parent_tool_use_id": None, "message": {
        "content": [{"type": "text", "text": reply}]}})
    out({"type": "result", "subtype": "success", "duration_ms": 5,
         "usage": {"input_tokens": 1, "output_tokens": 2},
         "permission_denials": []})
    life(uuid, "completed")
'''

FAKE_TUI = r'''#!/usr/bin/env python3
"""The same fake claude as a terminal program, after
rs/agentctl/tests/fixtures/fake_claude.txt. It draws a composer agentctl
can recognise, answers a pasted prompt at once, and holds no clock: a
turn that ends on a timer would make the eval's waits guesses.
"""
import json, os, select, sys, termios, tty
ROOT = __ROOT__
with open(os.path.join(ROOT, "fakes", "argv.log"), "a") as handle:
    handle.write(json.dumps(sys.argv[1:]) + "\n")
RULE = "\u2500" * 40
transcript = ["fake harness ready"]
composer = ""
def draw():
    rows = transcript[-10:] + [RULE, "\u276f\u00a0" + composer, RULE,
                               "  \u23f5\u23f5 auto mode on"]
    os.write(1, ("\x1b[H\x1b[2J" + "\r\n".join(rows) + "\r\n").encode())
def submit(prompt):
    global composer
    composer = ""
    text = prompt
    if text.startswith("[from ") and "] " in text:
        text = text.split("] ", 1)[1]
    transcript.append("\u276f " + prompt)
    transcript.append("\u2022 done: " + text)
    draw()
def main():
    global composer
    fd = sys.stdin.fileno()
    old = termios.tcgetattr(fd)
    tty.setraw(fd)
    os.write(1, b"\x1b[?2004h")
    buf = b""
    paste = False
    try:
        draw()
        while True:
            ready, _, _ = select.select([fd], [], [], 0.1)
            if not ready:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            buf += chunk
            while buf:
                if buf.startswith(b"\x1b[200~"):
                    paste, buf = True, buf[6:]
                    continue
                if buf.startswith(b"\x1b[201~"):
                    paste, buf = False, buf[6:]
                    draw()
                    continue
                if buf.startswith(b"\x1b"):
                    if len(buf) < 2:
                        break
                    if buf[1:2] == b"[":
                        end = None
                        for i in range(2, min(len(buf), 16)):
                            if 0x40 <= buf[i] <= 0x7E:
                                end = i + 1
                                break
                        if end is None:
                            break
                        buf = buf[end:]
                    else:
                        buf = buf[2:]
                    continue
                byte, buf = buf[0], buf[1:]
                if byte in (13, 10) and not paste:
                    submit(composer)
                elif byte in (13, 10):
                    composer += " "
                elif byte in (127, 8):
                    composer = composer[:-1]
                    draw()
                elif byte >= 32:
                    text = bytes([byte])
                    while True:
                        try:
                            char = text.decode()
                            break
                        except UnicodeDecodeError:
                            if not buf:
                                char = ""
                                break
                            text += bytes([buf[0]])
                            buf = buf[1:]
                    composer += char
                    if not paste:
                        draw()
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, old)
        os.write(1, b"\x1b[?2004l\r\n")
if __name__ == "__main__":
    main()
'''


def fake_claude_source(root: Path) -> str:
    """One ``claude`` on PATH that answers in whichever mode it's asked.

    Headless launches carry ``-p`` and interactive ones don't, which is
    the real harness's own distinction, so the eval needs no second
    binary and no suite variable to point agentctl at either half.
    """
    sources = {
        "headless": FAKE_CLAUDE.replace("__ROOT__", repr(str(root))),
        "tui": FAKE_TUI.replace("__ROOT__", repr(str(root))),
    }
    return ("#!/usr/bin/env python3\nimport sys\n"
            f"SOURCES = {sources!r}\n"
            "MODE = 'headless' if '-p' in sys.argv[1:] else 'tui'\n"
            "exec(compile(SOURCES[MODE], 'claude', 'exec'),"
            " {'__name__': '__main__'})\n")


class EvalFailure(Exception):
    """One named phase/step didn't hold; the message carries both."""

    def __init__(self, phase: str, step: str, detail: str) -> None:
        super().__init__(f"{phase} step {step}: {detail}")
        self.phase = phase
        self.step = step
        self.detail = detail


def require(condition: bool, phase: str, step: str, detail: str) -> None:
    if not condition:
        raise EvalFailure(phase, step, detail)


@dataclass(frozen=True)
class CommandRecord:
    label: str
    returncode: int
    stdout: str
    stderr: str
    ordinary: bool = True
    # The capture manifest records every command it ran, so the record
    # keeps the whole argument list and the registry it named.
    args: tuple[str, ...] = ()
    registry: str = ""


def clean_environment(root: Path) -> dict[str, str]:
    """The whole environment agentctl gets. Nothing is inherited."""
    return {
        "HOME": str(root / "home"),
        "XDG_CONFIG_HOME": str(root / "xdg-config"),
        "XDG_CACHE_HOME": str(root / "xdg-cache"),
        "XDG_DATA_HOME": str(root / "xdg-data"),
        "XDG_STATE_HOME": str(root / "xdg-state"),
        "XDG_RUNTIME_DIR": str(root / "xdg-runtime"),
        "TMPDIR": str(root / "tmp"),
        "PATH": os.pathsep.join(
            str(root / name) for name in ("dist", "bin", "sysbin")),
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "TERM": "xterm",
    }


def interactive_environment(root: Path) -> dict[str, str]:
    """The clean environment plus a tmux socket directory inside it.

    Without this the interactive walk would put its server socket under
    the host's temp directory, which is state the tree check couldn't
    see and a server another eval could collide with.
    """
    return {**clean_environment(root), "TMUX_TMPDIR": str(root / "tmp")}


def prepare_root(root: Path) -> None:
    for name in ("home", "work", "bin", "sysbin", "dist", "fakes",
                 *EMPTY_DIRS):
        (root / name).mkdir(parents=True, exist_ok=True)
    (root / "xdg-runtime").chmod(0o700)


def install_system_basics(
        root: Path,
        which: Callable[[str], str | None] = shutil.which) -> list[str]:
    """Link the named basics the host has; return the required ones it hasn't."""
    missing: list[str] = []
    for name in SYSTEM_BASICS:
        found = which(name)
        if found is None:
            if name in REQUIRED_BASICS:
                missing.append(name)
            continue
        link = root / "sysbin" / name
        if not link.exists() and not link.is_symlink():
            link.symlink_to(found)
    return missing


def absent_tool_problems(root: Path) -> list[str]:
    problems: list[str] = []
    for directory in ("dist", "bin", "sysbin"):
        for name in ABSENT_TOOLS:
            if (root / directory / name).exists():
                problems.append(f"{name} is reachable in {directory}/")
    return problems

def tree_entries(root: Path) -> dict[str, str]:
    """Every entry below root, by relative POSIX path, with its kind.

    Sockets and directories count beside files, because a leftover
    control socket or an empty journal directory is still hidden state.
    """
    entries: dict[str, str] = {}
    if not root.exists():
        return entries
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root).as_posix()
        mode = path.lstat().st_mode
        if stat.S_ISLNK(mode):
            kind = "symlink"
        elif stat.S_ISDIR(mode):
            kind = "dir"
        elif stat.S_ISREG(mode):
            kind = "file"
        elif stat.S_ISSOCK(mode):
            kind = "socket"
        else:
            kind = "other"
        entries[relative] = kind
    return entries


def core_tree_problems(entries: Mapping[str, str]) -> list[str]:
    """Why a final tree isn't core alone, if it isn't.

    Allowed is the copied binary, the fake and its transcript, the
    linked basics, and the three registries the eval named. The
    headless event log lives inside a registry and agentctl already
    owns it, so it stays; an assignment journal, a tracker cache, a
    unit or a timer would arrive under one of the forbidden names or
    suffixes wherever somebody put it.
    """
    problems: list[str] = []
    fixed_files = {"bin/claude", "dist/agentctl"}
    fixed_dirs = {"bin", "dist", "fakes", "home", "sysbin", "work",
                  *EMPTY_DIRS}
    for name in sorted(entries):
        components = name.split("/")
        if FORBIDDEN_COMPONENTS.intersection(components):
            problems.append(f"forbidden state: {name}")
            continue
        if name.endswith((".service", ".timer", ".socket", ".target")):
            problems.append(f"service state: {name}")
            continue
        if entries[name] == "socket":
            problems.append(f"leftover socket: {name}")
            continue
        if name in fixed_files or (name in fixed_dirs
                                   and entries[name] == "dir"):
            continue
        if name.startswith("sysbin/") and entries[name] == "symlink":
            continue
        if name.startswith(("fakes/", "home/.claude", "home/.claude/")):
            continue
        # The pane's own shell writes its history in the disposable
        # HOME. That's the shell's file, not agentctl state.
        if name == "home/.bash_history":
            continue
        if any(name == registry or name.startswith(registry + "/")
               for registry in REGISTRIES):
            continue
        problems.append(f"state outside the registries and fakes: {name}")
    if not any(name.startswith("work/.agentctl/agents/")
               or "/archive/" in name for name in entries):
        problems.append("the core registry holds no agent state at all")
    if not any("/queue/processed/" in name for name in entries):
        problems.append("no processed queue history was written")
    if not any(name.startswith("home/.claude/projects/")
               and name.endswith(".jsonl") for name in entries):
        problems.append("the fake harness wrote no transcript")
    return problems


def reporting_tree_problems(entries: Mapping[str, str]) -> list[str]:
    """Why a tree after reporting isn't core plus one store, if it isn't.

    Enabling reporting may add exactly two things: the ``mb`` binary
    beside agentctl in ``dist/``, and the store in the working
    directory. Everything else still answers to the core rule, so a
    service, a timer, a tracker cache or a second journal somewhere
    else fails here for the same reason it failed before reporting.
    """
    rest = {name: kind for name, kind in entries.items()
            if name != "dist/mb"
            and name != "work/.minibeads"
            and not name.startswith("work/.minibeads/")}
    problems = core_tree_problems(rest)
    if entries.get("dist/mb") != "file":
        problems.append("reporting ran without its mb binary in dist/")
    if "work/.minibeads/assignments/config.json" not in entries:
        problems.append("the eval store never opted into assignments")
    if not any(name.startswith("work/.minibeads/assignments/records/")
               for name in entries):
        problems.append("reporting left no assignment journal")
    if not any(name.startswith("work/.minibeads/issues/")
               for name in entries):
        problems.append("the human issue the store started with is gone")
    return problems


def roster_counts(roster: Mapping[str, object]) -> dict[str, int]:
    """A roster's counts as numbers, refusing a shape the eval can't judge."""
    counts = roster.get("counts")
    if not isinstance(counts, dict):
        raise EvalFailure("reporting", "roster",
                          f"the roster carries no counts: {roster!r}")
    return {str(k): v for k, v in counts.items() if isinstance(v, int)}


def roster_agents(roster: Mapping[str, object]) -> list[dict[str, object]]:
    agents = roster.get("agents")
    if not isinstance(agents, list):
        raise EvalFailure("reporting", "roster",
                          f"the roster carries no agents: {roster!r}")
    return [as_mapping(row, "reporting", "roster", "roster agent")
            for row in agents]


def roster_kinds(roster: Mapping[str, object]) -> list[str]:
    findings = roster.get("findings")
    if not isinstance(findings, list):
        return []
    return [str(as_mapping(f, "reporting", "roster", "finding").get("kind"))
            for f in findings]


def missing_tool_ambience(records: Sequence[CommandRecord]) -> list[str]:
    """One line per absent-tool leak into an ordinary command.

    Repeats collapse by command and phrase, since ``status`` polled in
    a wait isn't twenty findings. A warning on stderr and a JSON field
    reporting the same absence both count, because section 8.3 doesn't
    give machine-readable output a pass. The decided tab-timer warning
    on a start is the one exception, and it holds in both spellings.
    """
    seen: dict[tuple[str, str], str] = {}
    for record in records:
        if not record.ordinary:
            continue
        for stream, line in _record_lines(record):
            if _accepted_tab_timer(record, stream, line):
                continue
            lowered = line.lower()
            for phrase in AMBIENCE:
                if phrase in lowered:
                    seen.setdefault((record.label.split()[0], phrase),
                                    f"{record.label}: {line.strip()}")
    return [seen[key] for key in sorted(seen)]


def _record_lines(record: CommandRecord) -> list[tuple[str, str]]:
    return ([("stderr", line) for line in record.stderr.splitlines()]
            + [("stdout", line) for line in record.stdout.splitlines()])


def _accepted_tab_timer(record: CommandRecord, stream: str,
                        line: str) -> bool:
    if not record.ordinary or record.label.split()[0] != "start":
        return False
    accepted = (ACCEPTED_TAB_TIMER_WARNING if stream == "stderr"
                else ACCEPTED_TAB_TIMER_JSON_LINE)
    return line.strip() == accepted


def accepted_tab_timer_warnings(
        records: Sequence[CommandRecord]) -> list[str]:
    """The decided start warning, once per command that carried it.

    A start that carries it in both spellings still counts once, under
    the stderr line, since stderr is read first.
    """
    seen: dict[str, str] = {}
    for record in records:
        for stream, line in _record_lines(record):
            if _accepted_tab_timer(record, stream, line):
                seen.setdefault(record.label,
                                f"{record.label}: {line.strip()}")
    return [seen[key] for key in sorted(seen)]


def ancestor_pids(proc: Path, pid: int) -> set[int]:
    found = {pid}
    current = pid
    while current > 1:
        try:
            stat_text = (proc / str(current) / "stat").read_text(
                encoding="utf-8", errors="replace")
        except OSError:
            break
        # The comm field may hold spaces and parentheses; fields after
        # the last closing parenthesis are state, ppid, and the rest.
        fields = stat_text.rpartition(")")[2].split()
        if len(fields) < 2 or not fields[1].isdigit():
            break
        current = int(fields[1])
        if current in found:
            break
        found.add(current)
    return found


def leftover_processes(root: Path, proc: Path = Path("/proc"),
                       own_pid: int | None = None) -> list[str]:
    """Processes whose command line names this eval root.

    The eval and its ancestors don't count, since their own command
    lines may spell ``--root``. Everything else does, wrapper, fake
    harness and any daemon a command thought it should leave behind.
    """
    excluded = ancestor_pids(proc, own_pid or os.getpid())
    needle = str(root).encode()
    leftovers: list[str] = []
    if not proc.is_dir():
        return leftovers
    for entry in proc.iterdir():
        if not entry.name.isdigit() or int(entry.name) in excluded:
            continue
        try:
            cmdline = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        if needle in cmdline:
            text = cmdline.replace(b"\0", b" ").decode(
                "utf-8", errors="replace").strip()
            leftovers.append(f"pid {entry.name}: {text}")
    return sorted(leftovers)


def parse_json(text: str, phase: str, step: str) -> object:
    try:
        value: object = json.loads(text)
    except json.JSONDecodeError as exc:
        raise EvalFailure(phase, step,
                          f"expected JSON, got {text!r} ({exc})") from exc
    return value


def as_mapping(value: object, phase: str, step: str,
               what: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise EvalFailure(phase, step, f"{what} isn't a JSON object: {value!r}")
    result: dict[str, object] = {}
    for key, item in value.items():
        if not isinstance(key, str):
            raise EvalFailure(phase, step, f"{what} has a non-string key: {key!r}")
        result[key] = item
    return result


def socket_path_problem(root: Path) -> str | None:
    """Why this root can't hold a headless control socket, if it can't.

    Linux caps a Unix socket path at 108 bytes, and agentctl puts the
    socket deep inside the registry. A long pytest tmp path therefore
    fails every headless start, which the eval should name at setup
    instead of reporting as a core failure half a minute later.
    """
    socket = root / "work/.agentctl/agents/worker/control.sock"
    size = len(str(socket).encode())
    if size >= 108:
        return (f"the control socket path would be {size} bytes, past "
                f"Linux's 108: {socket}; name a shorter --root")
    return None


def overall_exit(findings: Sequence[str], not_covered: Sequence[str],
                 strict: bool) -> int:
    """0 for a complete map; strict mode also wants core to be clean."""
    return 1 if strict and (findings or not_covered) else 0


UUID_PATTERN = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-"
    r"[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
# Agent tokens and queue ids share one shape: a timestamp, a hyphen and
# the pid that minted the id. Only the pid is identity, so only it goes.
TOKEN_PATTERN = re.compile(r"\b(\d{16,})-(\d+)\b")
SENDER_PATTERN = re.compile(r"\[from [^\s\]]+ via agentctl\]")
LINE_PATTERN = re.compile(r"\bln-[0-9a-f]{12}\b")
DIGEST_PATTERN = re.compile(r"\b[0-9a-f]{64}\b")
PID_FIELDS = re.compile(r'("(?:pid|wrapper_pid)":\s*)(\d+)')
IDENTITY_FIELDS = ("executable_device", "executable_inode",
                   "starttime_ticks")
LOCAL_PATH_PATTERN = re.compile(
    r"(?<![A-Za-z0-9-])/(?:home|Users|tmp|var|usr|opt|etc|private)/")


def encoded_path(path: str) -> str:
    """A working directory as the harness spells it in a project name."""
    return re.sub(r"[^A-Za-z0-9]", "-", path)


def redaction_needles(root: Path) -> list[str]:
    """Strings a fixture may never carry, wherever the capture ran."""
    host = socket.gethostname()
    needles = [str(root), encoded_path(str(root)), host,
               host.split(".")[0], getpass.getuser(), str(Path.home()),
               encoded_path(str(Path.home()))]
    return sorted({needle for needle in needles if needle},
                  key=len, reverse=True)


def fixture_leaks(texts: Mapping[str, str],
                  needles: Sequence[str]) -> list[str]:
    """Local identity still sitting in a fixture's paths or contents.

    The named needles are the capturing host's own, which the capture
    knows and a later reader can't be asked to guess. A local absolute
    path or a sender header that isn't the fixture's counts anywhere,
    so the committed fixtures stay checkable on a machine that never
    saw the capture.
    """
    leaks: list[str] = []
    for name in sorted(texts):
        for where, text in (("path", name), ("contents", texts[name])):
            for needle in needles:
                if needle in text:
                    leaks.append(f"{name} ({where}) carries {needle!r}")
            if LOCAL_PATH_PATTERN.search(text):
                leaks.append(f"{name} ({where}) carries a local path")
            for sender in SENDER_PATTERN.findall(text):
                if FIXTURE_HOST not in sender:
                    leaks.append(
                        f"{name} ({where}) carries a sender: {sender}")
    return leaks


def json_shape(value: object) -> object:
    """Keys in order, container sizes and leaf types, without values."""
    if isinstance(value, dict):
        return tuple((str(key), json_shape(item))
                     for key, item in value.items())
    if isinstance(value, list):
        return ("list", tuple(json_shape(item) for item in value))
    if isinstance(value, bool) or value is None:
        return type(value).__name__
    return type(value).__name__


def text_shape(name: str, text: str) -> object | None:
    """The parsed shape of a JSON or JSONL file; None for plain text."""
    if name.endswith(".jsonl"):
        return tuple(json_shape(json.loads(line))
                     for line in text.splitlines() if line.strip())
    if name.endswith(".json"):
        return json_shape(json.loads(text))
    return None


def assignment_keys(value: object, prefix: str = "") -> list[str]:
    """Every key at any depth that claims an assignment fact."""
    found: list[str] = []
    if isinstance(value, dict):
        for key, item in value.items():
            path = f"{prefix}.{key}" if prefix else str(key)
            if "assignment" in str(key).lower():
                found.append(path)
            found += assignment_keys(item, path)
    elif isinstance(value, list):
        for index, item in enumerate(value):
            found += assignment_keys(item, f"{prefix}[{index}]")
    return found


def redact_fixture(texts: Mapping[str, str], root: Path,
                   needles: Sequence[str]
                   ) -> tuple[dict[str, str], dict[str, int]]:
    """Strip identity from paths and contents as text, consistently.

    Rewriting parsed JSON would lose the formatting, key order and
    float spellings the old binary chose, and those are part of what a
    fixture is for. So every replacement here is a string of the same
    kind in the same place: a uuid stays a uuid, a pid stays a number,
    a token keeps its timestamp and loses the pid that minted it, and
    one real value maps to one fixture value everywhere it appears,
    file names included. The caller proves the parsed shape of every
    JSON file survived, because a text rewrite that quietly changed a
    type would be worse than no fixture at all.

    What stays is worth naming too. Timestamps are the capture's real
    ones, since queue order and event sequence lean on them, and the
    binary's own commit in an event log stays, since that's the
    provenance the fixture exists to carry.
    """
    corpus = "\n".join([*texts, *texts.values()])
    pids = {match.group(2) for match in TOKEN_PATTERN.finditer(corpus)}
    pids |= {match.group(2) for match in PID_FIELDS.finditer(corpus)}
    fake_pids: dict[str, str] = {}
    candidate = 4100000
    for pid in sorted(pids, key=int):
        candidate += 1
        while str(candidate) in pids:
            candidate += 1
        fake_pids[pid] = str(candidate)
    replacements: list[tuple[str, dict[str, str]]] = [
        ("uuid", {value: f"00000000-0000-4000-8000-{index:012d}"
                  for index, value in enumerate(
                      sorted(set(UUID_PATTERN.findall(corpus))), 1)}),
        ("lineage-line", {value: f"ln-{index:012d}"
                          for index, value in enumerate(
                              sorted(set(LINE_PATTERN.findall(corpus))),
                              1)}),
        ("digest", {value: f"{index:064d}"
                    for index, value in enumerate(
                        sorted(set(DIGEST_PATTERN.findall(corpus))), 1)}),
        ("token-pid", {f"{stamp}-{pid}": f"{stamp}-{fake_pids[pid]}"
                       for stamp, pid in sorted(
                           set(TOKEN_PATTERN.findall(corpus)))}),
    ]
    identity: list[tuple[str, re.Pattern[str], dict[str, str]]] = []
    bases = {"executable_device": 100, "executable_inode": 1000000,
              "starttime_ticks": 100000}
    for field_name in IDENTITY_FIELDS:
        pattern = re.compile(rf'("{field_name}":\s*)(\d+)')
        values = sorted({match.group(2)
                         for match in pattern.finditer(corpus)}, key=int)
        identity.append((field_name, pattern, {
            value: str(bases[field_name] + index)
            for index, value in enumerate(values, 1)}))
    counts: dict[str, int] = {}

    def note(rule: str, amount: int) -> None:
        if amount:
            counts[rule] = counts.get(rule, 0) + amount

    def redact(text: str) -> str:
        text, amount = SENDER_PATTERN.subn(
            f"[from fixture@{FIXTURE_HOST} via agentctl]", text)
        note("sender", amount)
        for rule, old, new in (
                ("root-path", str(root), FIXTURE_PLACEHOLDER_ROOT),
                ("encoded-root", encoded_path(str(root)),
                 encoded_path(FIXTURE_PLACEHOLDER_ROOT))):
            note(rule, text.count(old))
            text = text.replace(old, new)
        for rule, mapping in replacements:
            for old, new in mapping.items():
                note(rule, text.count(old))
                text = text.replace(old, new)

        def pid_field(match: re.Match[str]) -> str:
            note("pid", 1)
            return match.group(1) + fake_pids[match.group(2)]

        text = PID_FIELDS.sub(pid_field, text)
        for field_name, pattern, mapping in identity:
            def identity_field(match: re.Match[str],
                               rule: str = field_name,
                               values: dict[str, str] = mapping) -> str:
                note(rule, 1)
                return match.group(1) + values[match.group(2)]

            text = pattern.sub(identity_field, text)
        # Anything the host still calls itself, after the known shapes
        # are gone. The leak check afterwards is what makes this fail
        # closed rather than hopeful.
        for needle in needles:
            if needle in (str(root), encoded_path(str(root))):
                continue
            note("host-and-user", text.count(needle))
            text = text.replace(needle, FIXTURE_HOST)
        return text

    return ({redact(name): redact(text) for name, text in texts.items()},
            counts)


def placeholder_text(text: str, root: Path) -> str:
    """A capture path or message with the fixture root in its place."""
    return (text.replace(str(root), FIXTURE_PLACEHOLDER_ROOT)
            .replace(encoded_path(str(root)),
                     encoded_path(FIXTURE_PLACEHOLDER_ROOT)))


def staged_text(text: str, staged: Path) -> str:
    """A fixture path or contents pointed at where the eval staged it."""
    return (text.replace(FIXTURE_PLACEHOLDER_ROOT, str(staged))
            .replace(encoded_path(FIXTURE_PLACEHOLDER_ROOT),
                     encoded_path(str(staged))))


def tree_hashes(root: Path) -> dict[str, str]:
    """Every entry below root, files by content and the rest by kind."""
    hashes: dict[str, str] = {}
    for name, kind in tree_entries(root).items():
        hashes[name] = (hashlib.sha256(
            (root / name).read_bytes()).hexdigest()
            if kind == "file" else kind)
    return hashes


def fixture_changes(before: Mapping[str, str],
                    after: Mapping[str, str]) -> tuple[list[str], list[str]]:
    """What a read rewrote, and what it merely added beside the record.

    The two aren't the same offence. Rewriting or removing a file an
    old binary wrote is a migration by stealth, whatever it's called,
    while an empty lock file today's binary takes out in a registry it
    read is worth naming in the receipt and no more.
    """
    rewritten = [name for name in sorted(before)
                 if after.get(name) != before[name]]
    added = [name for name in sorted(after) if name not in before]
    return rewritten, added


def manifest_mapping(manifest: Mapping[str, object], key: str,
                     phase: str) -> dict[str, object]:
    return as_mapping(manifest.get(key), phase, "manifest", key)


@dataclass
class CoreEval:
    source_binary: Path
    root: Path
    records: list[CommandRecord] = field(default_factory=list)
    findings: list[str] = field(default_factory=list)
    not_covered: list[str] = field(default_factory=list)
    old_records_source: Path = OLD_RECORDS_DEFAULT
    source_mb: Path | None = None
    staged_old: list[tuple[str, Path]] = field(default_factory=list)

    @property
    def binary(self) -> Path:
        return self.root / "dist/agentctl"

    @property
    def work(self) -> Path:
        return self.root / "work"

    @property
    def registry(self) -> Path:
        return self.work / ".agentctl"

    @property
    def mb(self) -> Path:
        return self.root / "dist/mb"

    @property
    def store(self) -> Path:
        return self.work / ".minibeads"

    def finding(self, name: str, detail: str) -> None:
        self.findings.append(name)
        print(f"FINDING {name}: {detail}")

    def uncovered(self, name: str, detail: str) -> None:
        self.not_covered.append(name)
        print(f"NOT-COVERED {name}: {detail}")

    def run(self, phase: str, step: str, *args: str,
            registry: Path | None = None, bare: bool = False,
            ordinary: bool = True, interactive: bool = False,
            home: Path | None = None,
            expect: int | None = 0) -> subprocess.CompletedProcess[str]:
        argv = [str(self.binary)]
        named = registry or self.registry
        if not bare:
            argv += ["--registry", str(named)]
        argv += list(args)
        environment = (interactive_environment(self.root) if interactive
                       else clean_environment(self.root))
        if home is not None:
            # An old registry gets the home its transcripts were captured
            # with, and nothing else changes: PATH, XDG and the rest are
            # still the clean environment today's binary is judged in.
            environment = {**environment, "HOME": str(home)}
        try:
            proc = subprocess.run(
                argv, cwd=self.work, env=environment,
                capture_output=True, text=True, check=False,
                timeout=COMMAND_TIMEOUT_SECONDS)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise EvalFailure(phase, step,
                              f"{shlex.join(argv)} didn't run: {exc}") from exc
        self.records.append(CommandRecord(
            label=" ".join(args[:2]), returncode=proc.returncode,
            stdout=proc.stdout, stderr=proc.stderr, ordinary=ordinary,
            args=tuple(args), registry="" if bare else str(named)))
        if expect is not None and proc.returncode != expect:
            raise EvalFailure(
                phase, step,
                f"{shlex.join(argv)} exited {proc.returncode}, expected "
                f"{expect}\nstdout: {proc.stdout}\nstderr: {proc.stderr}")
        return proc

    def json_run(self, phase: str, step: str, *args: str,
                 registry: Path | None = None, ordinary: bool = True,
                 interactive: bool = False, home: Path | None = None,
                 expect: int | None = 0) -> object:
        proc = self.run(phase, step, *args, registry=registry,
                        ordinary=ordinary, interactive=interactive,
                        home=home, expect=expect)
        return parse_json(proc.stdout, phase, step)

    def status(self, phase: str, step: str, name: str = "worker",
               registry: Path | None = None) -> dict[str, object]:
        return as_mapping(
            self.json_run(phase, step, "status", name, registry=registry),
            phase, step, "status")

    def names(self, phase: str, step: str,
              registry: Path | None = None) -> list[object]:
        listed = self.json_run(phase, step, "list", registry=registry)
        require(isinstance(listed, list), phase, step,
                f"list isn't a JSON list: {listed!r}")
        return [as_mapping(row, phase, step, "list row").get("name")
                for row in listed] if isinstance(listed, list) else []

    def wait_for(self, phase: str, step: str, what: str,
                 check: Callable[[], bool]) -> None:
        """Wait on a condition, never on a budget the product must beat."""
        deadline = time.monotonic() + WAIT_TIMEOUT_SECONDS
        while not check():
            require(time.monotonic() < deadline, phase, step,
                    f"gave up after {WAIT_TIMEOUT_SECONDS} s waiting for {what}")
            time.sleep(0.2)

    def tail(self, phase: str, step: str, name: str = "worker") -> str:
        return self.run(phase, step, "tail", name).stdout

    def wait_tail(self, phase: str, step: str, needle: str,
                  name: str = "worker") -> str:
        seen: list[str] = []

        def found() -> bool:
            seen[:] = [self.tail(phase, step, name)]
            return needle in seen[0]

        self.wait_for(phase, step, f"{needle!r} in tail {name}", found)
        return seen[0]

    def fake_inputs(self) -> str:
        path = self.root / "fakes/inputs.log"
        return path.read_text(encoding="utf-8") if path.is_file() else ""

    def start_headless(self, phase: str, step: str, name: str,
                       *extra: str, registry: Path | None = None,
                       detached: bool = True,
                       expect: int | None = 0
                       ) -> subprocess.CompletedProcess[str]:
        args = ["start", name, "--mode", "headless", "--harness", "claude",
                "--effort", "high", BYPASS, "--cwd", str(self.work), *extra]
        if detached:
            args.append("--detached")
        return self.run(phase, step, *args, registry=registry, expect=expect)

    def setup(self) -> None:
        phase = "setup (clean environment)"
        problem = socket_path_problem(self.root)
        require(problem is None, phase, "socket-path", problem or "")
        prepare_root(self.root)
        missing = install_system_basics(self.root)
        require(not missing, phase, "system-basics",
                f"the host hasn't got required basics: {missing}")
        shutil.copy2(self.source_binary, self.binary)
        self.binary.chmod(0o755)
        fake = self.root / "bin/claude"
        fake.write_text(fake_claude_source(self.root), encoding="utf-8")
        fake.chmod(0o755)
        problems = absent_tool_problems(self.root)
        require(not problems, phase, "absent-tools", "; ".join(problems))
        require(sorted(p.name for p in (self.root / "dist").iterdir())
                == ["agentctl"], phase, "dist-alone",
                "dist/ holds more than the binary under test")
        digest = hashlib.sha256(self.binary.read_bytes()).hexdigest()
        version = self.run(phase, "version", "--version", bare=True,
                           ordinary=False).stdout.strip().replace("\n", " ")
        capabilities = as_mapping(
            self.json_run(phase, "capabilities", "capabilities",
                          ordinary=False), phase, "capabilities", "capabilities")
        require("assignment" not in json.dumps(capabilities).lower(),
                phase, "capabilities",
                "capabilities now names assignments; this eval's "
                "not-covered receipts need revisiting")
        print(f"{phase}: PASS — {self.source_binary} copied alone to "
              f"dist/agentctl (sha256 {digest[:16]}…, {version}); PATH "
              f"holds dist, the fake claude and "
              f"{len(list((self.root / 'sysbin').iterdir()))} linked system "
              "basics, and none of " + ", ".join(ABSENT_TOOLS) + ".")

    def empty_registry(self) -> None:
        phase = "empty (nothing configured)"
        require(self.json_run(phase, "list", "list") == [], phase, "list",
                "a clean directory already lists agents")
        doctor = as_mapping(self.json_run(phase, "doctor", "doctor"),
                            phase, "doctor", "doctor")
        require(doctor.get("clean") is True, phase, "doctor",
                f"doctor isn't clean on nothing: {doctor!r}")
        profiles = as_mapping(self.json_run(phase, "profiles", "profiles"),
                              phase, "profiles", "profiles")
        require(profiles.get("profiles") == [], phase, "profiles",
                f"a cached profile leaked in: {profiles!r}")
        require(not self.registry.exists(), phase, "no-state",
                "reading an empty directory created a registry")
        print(f"{phase}: PASS — list [], doctor clean, no profiles, and "
              "the reads created no registry.")

    def default_headless(self) -> None:
        """The start a new user would type, without knowing --detached."""
        phase = "default headless start"
        registry = self.root / "default-registry"
        proc = self.start_headless(phase, "start", "worker",
                                   registry=registry, detached=False,
                                   expect=None)
        if proc.returncode == 0:
            started = as_mapping(parse_json(proc.stdout, phase, "start"),
                                 phase, "start", "start")
            require(started.get("wrapper_launch") == "detached", phase,
                    "launch-form",
                    "with no systemctl the start didn't say it ran "
                    f"detached: {started.get('wrapper_launch')!r}")
            require(self.names(phase, "list", registry) == ["worker"],
                    phase, "list", "the default start registered nothing")
            self.run(phase, "stop", "stop", "worker", registry=registry)
            self.wait_for(phase, "no-processes", "the wrapper to exit",
                          lambda: not leftover_processes(self.root))
            print(f"{phase}: PASS — start --mode headless works without "
                  "--detached where there's no systemctl at all, and "
                  "the result names the detached form it ran. A manager "
                  "that isn't answering still refuses, because that's "
                  "usually transient and quietly dropping supervision "
                  "would outlast it; the unit test pins both directions, "
                  "since this environment can only stage one.")
            # The half this environment can't stage, said as a finding
            # rather than buried in a pass.
            self.finding(
                "default-headless-installs-unit",
                "read from the code, not watched here, because a clean "
                "environment has no systemctl to answer with: "
                "launch_wrapper_systemd in subagents/headless.rs writes "
                "agentctl-headless-NAME.service under the user unit "
                "directory, reloads the manager and enables the unit, "
                "so where a manager does answer an ordinary start "
                "installs a service, which section 8.3 says core "
                "doesn't do. Flipping that default would take "
                "supervision away from every lane that has it today, so "
                "it wants an owner decision and a migration -- detached "
                "by default with units opt-in, plus what happens to "
                "units already installed -- rather than a fallback.")
            return
        refusal = (proc.stdout + proc.stderr).strip()
        require(proc.returncode == 75 and "systemd" in refusal
                and "--detached" in refusal, phase, "start",
                f"the default start failed some other way: {refusal!r}")
        require(not registry.exists(), phase, "no-record",
                "the refused default start still wrote a registry")
        self.finding(
            "default-headless-needs-systemd",
            f"exit 75, {refusal} The refusal is clean and writes "
            "nothing, but core's ordinary start still reaches for a "
            "user unit first, and only somebody who already knows "
            "--detached gets the small product. On a host whose "
            "manager answers, that unit is a service an ordinary "
            "command installed, which section 8.3 says core doesn't do.")

    def headless_walk(self) -> str:
        phase = "headless (the small product)"
        started = as_mapping(parse_json(
            self.start_headless(phase, "start", "worker", "--pinned").stdout,
            phase, "start"), phase, "start", "start")
        session = started.get("session")
        require(isinstance(session, str) and bool(session), phase, "start",
                f"start named no session: {started!r}")
        require(started.get("adapter") == "harness-wrapper"
                and started.get("backend") == "none"
                and started.get("agent_status") == "idle", phase, "start",
                f"the headless start isn't an idle wrapper lane: {started!r}")
        self.start_headless(phase, "start-reviewer", "reviewer")
        require(sorted(str(n) for n in self.names(phase, "list"))
                == ["reviewer", "worker"], phase, "list",
                "list doesn't show both headless agents")
        status = self.status(phase, "status")
        require(status.get("session") == session
                and status.get("lifecycle") == "running"
                and "assignment" not in status, phase, "status",
                f"status doesn't describe the started lane: {status!r}")
        record = as_mapping(parse_json(
            (self.registry / "agents/worker/agent.json").read_text(
                encoding="utf-8"), phase, "record"), phase, "record", "record")
        if status.get("pinned") is True and record.get("pinned") is True:
            print("headless pinned: PASS — start --pinned records the "
                  "persistent lane, and status shows it.")
        else:
            self.finding(
                "headless-pinned-dropped",
                "start --pinned exited 0, but status and the "
                "record don't both carry pinned, so a headless lane can't be "
                "the persistent lane the flag promises. Section 8.3's "
                "old-record fixtures need that boolean to mean "
                "something in every mode.")
        self.run(phase, "set-standing", "set", "worker", "--standing")
        require(self.status(phase, "standing").get("standing") is True,
                phase, "standing", "set --standing didn't stick")

        sent = as_mapping(self.json_run(phase, "send", "send", "worker",
                                        "hello core"),
                          phase, "send", "send")
        require(sent.get("outcome") == "delivered", phase, "send",
                f"an idle send wasn't delivered: {sent!r}")
        self.wait_tail(phase, "tail", "echo:")
        self.wait_tail(phase, "tail", "hello core")
        self.json_run(phase, "send-reviewer", "send", "reviewer",
                      "hello reviewer")
        self.wait_tail(phase, "tail-reviewer", "hello reviewer", "reviewer")

        # A turn held open on a file, then a prompt queued behind it.
        # The default send blocks until delivery, so --queue-only is
        # the form that lets this eval look at the queue while it waits.
        self.json_run(phase, "hold", "send", "worker", "HOLD-TURN please")
        self.wait_for(phase, "held", "the fake to hold its turn",
                      lambda: (self.root / "fakes/held-turn").is_file())
        self.wait_for(phase, "working", "worker to report working",
                      lambda: self.status(phase, "working").get(
                          "agent_status") == "working")
        queued = as_mapping(self.json_run(
            phase, "queue", "send", "worker", "queued behind the turn",
            "--queue-only"), phase, "queue", "queued send")
        require(queued.get("outcome") == "pending", phase, "queue",
                f"the send behind a turn wasn't pending: {queued!r}")
        queue_state = as_mapping(self.status(phase, "queue-state").get(
            "queue_state"), phase, "queue-state", "queue_state")
        require(queue_state.get("pending") == 1, phase, "queue-state",
                f"the queue doesn't hold one prompt: {queue_state!r}")
        require("queued behind the turn" not in self.fake_inputs(),
                phase, "not-delivered-early",
                "the queued prompt reached a busy harness")
        if (self.root / "fakes").is_dir():
            (self.root / "fakes/release").touch()
        self.wait_tail(phase, "queued-delivered", "queued behind the turn")
        self.wait_for(phase, "idle-again", "worker to go idle",
                      lambda: self.status(phase, "idle-again").get(
                          "agent_status") == "idle")
        require(self.fake_inputs().count("queued behind the turn") == 1,
                phase, "exactly-once",
                "the queued prompt didn't reach the harness exactly once: "
                + self.fake_inputs())

        for marker, needle in (("SAY-DONE", "DONE: fake says"),
                               ("SAY-BLOCKED", "BLOCKED: fake says")):
            self.json_run(phase, marker, "send", "worker", marker)
            self.wait_tail(phase, marker, needle)
            self.wait_for(phase, marker, "worker to settle",
                          lambda: self.status(phase, marker).get(
                              "agent_status") == "idle")
        status = self.status(phase, "verdicts")
        require(status.get("lifecycle") == "running"
                and sorted(str(n) for n in self.names(phase, "verdicts"))
                == ["reviewer", "worker"]
                and not (self.registry / "archive").exists(),
                phase, "verdicts",
                "DONE:/BLOCKED: prose retired, removed or archived "
                f"something: {status!r}")
        # The interrupt runs after the verdicts on purpose. Measured
        # on the snapshot this eval was written against, the first
        # send after an interrupted turn took 30 s to queue, which
        # looks like a lock or working-evidence timeout; an eval that
        # pays that on every run would teach people to skip it. The
        # delay is a product question for the handoff, not something
        # this walk needs to re-prove by wall clock.
        self.json_run(phase, "hold-interrupt", "send", "worker",
                      "HOLD-INTERRUPT please")
        self.wait_for(phase, "held-interrupt", "the fake to hold for interrupt",
                      lambda: (self.root / "fakes/held-interrupt").is_file())
        self.json_run(phase, "interrupt", "interrupt", "worker")
        self.wait_for(phase, "interrupted", "worker to go idle after interrupt",
                      lambda: self.status(phase, "interrupted").get(
                          "agent_status") == "idle")

        doctor = as_mapping(self.json_run(phase, "doctor", "doctor"),
                            phase, "doctor", "doctor")
        require(doctor.get("clean") is True, phase, "doctor",
                f"doctor isn't clean over local records: {doctor!r}")
        approvals = as_mapping(self.json_run(
            phase, "approvals", "approvals", "worker"),
            phase, "approvals", "approvals")
        require(approvals.get("pending") == 0, phase, "approvals",
                f"approvals invented a prompt: {approvals!r}")
        self.json_run(phase, "drain", "drain", "worker")
        self.json_run(phase, "history", "history", "worker", "--json")

        # Pane verbs on a headless lane refuse by name, which is the
        # matrix being honest. Pause, resume and restart are different:
        # section 8.3 keeps them in core, and the wrapper offers none.
        for args in (("read", "worker"), ("wait", "worker")):
            proc = self.run(phase, args[0], *args, ordinary=False, expect=75)
            require("headless agent" in proc.stderr
                    and "tail" in proc.stderr, phase, args[0],
                    f"{args[0]} didn't refuse by name: {proc.stderr!r}")
        refused: list[str] = []
        for args in (("pause", "worker"), ("resume", "worker"),
                     ("restart", "worker")):
            proc = self.run(phase, args[0], *args, ordinary=False,
                            expect=None)
            if proc.returncode != 0:
                refused.append(f"{args[0]} exit {proc.returncode}: "
                               + proc.stderr.strip())
        if refused:
            self.uncovered(
                "headless-pause-resume-restart",
                "; ".join(refused) + " Revive covers the relaunch half "
                "below, but nothing pauses automation input to a "
                "headless lane that's still running.")
        print(f"{phase}: PASS — two detached headless agents started, "
              "listed and inspected; a prompt queued behind a held turn "
              "stayed pending in the durable queue and arrived exactly "
              "once, an interrupt ended a held turn, DONE:/BLOCKED: "
              "retired nothing, and doctor is clean over local records.")
        return session if isinstance(session, str) else ""

    def stop_and_revive(self, session: str) -> None:
        phase = "stop and revive by name"
        self.json_run(phase, "stop-reviewer", "stop", "reviewer")
        stopped = as_mapping(self.json_run(phase, "stop", "stop", "worker"),
                             phase, "stop", "stop")
        require(stopped.get("wrapper_asked_to_stop") is True
                and stopped.get("session") == session, phase, "stop",
                f"stop didn't archive the worker it stopped: {stopped!r}")
        require(self.names(phase, "list") == [], phase, "list",
                "stopped agents still list as live")
        self.wait_for(phase, "no-processes", "both wrappers to exit",
                      lambda: not leftover_processes(self.root))
        plain = self.run(phase, "revive", "revive", "worker", expect=None)
        if plain.returncode != 0:
            if "--archived" in plain.stderr:
                print("plain revive after stop: PASS — the refusal names "
                      f"the archived record and the flag: "
                      f"{plain.stderr.strip()} The flag stays explicit, "
                      "since stop was deliberate and a bare revive in a "
                      "loop shouldn't resurrect what an operator retired.")
            else:
                self.finding(
                    "plain-revive-after-stop",
                    f"revive worker exit {plain.returncode}: "
                    f"{plain.stderr.strip()} Section 8.3's eval stops "
                    "everything and revives one lane by name, and today "
                    "that needs --archived, which the refusal doesn't "
                    "mention even though the archive is right there.")
            plan = as_mapping(self.json_run(
                phase, "revive-dry-run", "revive", "worker", "--archived",
                "--dry-run"), phase, "revive-dry-run", "revive plan")
            require(plan.get("action") == "revive", phase, "revive-dry-run",
                    f"the archived lane has no revive plan: {plan!r}")
            proc = self.run(phase, "revive-archived", "revive", "worker",
                            "--archived")
        else:
            proc = plain
        revived = as_mapping(parse_json(proc.stdout, phase, "revive"),
                             phase, "revive", "revive")
        require(revived.get("revived") is True
                and revived.get("session") == session
                and revived.get("agent_status") == "idle", phase, "revive",
                f"revive didn't resume the recorded session: {revived!r}")
        argv_log = (self.root / "fakes/argv.log").read_text(encoding="utf-8")
        require(f'"--resume", "{session}"' in argv_log, phase, "resume-argv",
                f"the harness wasn't relaunched with --resume: {argv_log}")
        self.json_run(phase, "send-after", "send", "worker",
                      "hello after revive")
        self.wait_tail(phase, "tail-after", "hello after revive")
        self.wait_for(phase, "idle-after", "the revived worker to go idle",
                      lambda: self.status(phase, "idle-after").get(
                          "agent_status") == "idle")
        history = as_mapping(self.json_run(
            phase, "history", "history", "worker", "--json"),
            phase, "history", "history")
        require("revived" in json.dumps(history), phase, "history",
                f"history doesn't show the revive: {history!r}")
        self.json_run(phase, "stop-final", "stop", "worker")
        self.wait_for(phase, "no-processes-final", "the wrapper to exit",
                      lambda: not leftover_processes(self.root))
        print(f"{phase}: PASS — everything stopped with no process left, "
              "worker revived resuming its recorded session, answered a "
              "new prompt, and stopped again.")

    def optional_refusals(self) -> None:
        phase = "optional features, asked for by name"
        registry = self.root / "refusal-registry"
        cases = (
            ("slot", 75, "needs a wrkslots executable",
             ("start", "slotted", "--mode", "headless", "--harness",
              "claude", "--effort", "high", BYPASS, "--detached",
              "--cwd", str(self.work), "--slot", "lane1")),
            ("herdr", 75, "Herdr executable not found: herdr",
             ("start", "pane-agent", "--cwd", str(self.work), "--harness",
              "claude", "--effort", "high", BYPASS,
              "--startup-timeout", "5")),
            ("tmux", 75, "cannot run tmux",
             ("start", "tmux-agent", "--term-backend", "tmux", "--cwd",
              str(self.work), "--harness", "claude", "--effort", "high",
              BYPASS, "--startup-timeout", "5")),
            ("assignment", 2, "unrecognized subcommand 'assignment'",
             ("assignment", "list")),
            ("revive-for", 2, "unexpected argument '--for'",
             ("revive", "worker", "--for", "a-deliverable")),
            ("chat", 2, "--bridge-state",
             ("chat", "status")),
        )
        said: list[str] = []
        for step, code, needle, args in cases:
            proc = self.run(phase, step, *args, registry=registry,
                            ordinary=False, expect=code)
            require(needle in proc.stderr, phase, step,
                    f"the refusal doesn't name what's missing: "
                    f"{proc.stderr!r}")
            said.append(f"{step} exit {code} ({needle})")
        retained = sorted(
            path.name for path in (registry / "agents").iterdir()
            if path.is_dir()) if (registry / "agents").is_dir() else []
        if not retained:
            # The proof that matters isn't the absent directory, it's
            # that the commands a user runs next still work.
            require(self.names(phase, "list-after", registry) == [],
                    phase, "list-after",
                    "a refused interactive start left something listed")
            doctor = as_mapping(
                self.json_run(phase, "doctor-after", "doctor",
                              registry=registry),
                phase, "doctor-after", "doctor")
            require(doctor.get("clean") is True, phase, "doctor-after",
                    f"doctor isn't clean after the refusals: {doctor!r}")
            print("missing backend: PASS — the Herdr and tmux refusals "
                  "came before any record, so list answers [] and "
                  "doctor is clean. A launch that starts and then fails "
                  "still retains its record, because that one may have "
                  "created a tab worth inspecting.")
        else:
            poisoned = self.run(phase, "doctor", "doctor", registry=registry,
                              ordinary=False, expect=None)
            self.finding(
                "missing-backend-retains-record",
                "the Herdr and tmux refusals came after the record was "
                f"written, so {retained} stay registered as "
                "launch_failed and list then exits 1 on their probe "
                f"errors. Doctor over that registry exits "
                f"{poisoned.returncode}: {poisoned.stderr.strip()} A core "
                "user who tries an interactive start once has poisoned "
                "list and doctor until they find the dead-record "
                "retirement command.")
        print(f"{phase}: PASS — every absent optional feature refused "
              "by name: " + "; ".join(said) + ".")

    def tmux_command(self, *args: str) -> subprocess.CompletedProcess[str]:
        """The eval's own tmux, for server cleanup only."""
        return subprocess.run(
            [str(self.root / "sysbin/tmux"), "-L", TMUX_SOCKET, *args],
            cwd=self.work, env=interactive_environment(self.root),
            capture_output=True, text=True, check=False, timeout=30)

    def interactive_walk(self) -> bool:
        """Start, send, read and stop on a real tmux server.

        This runs only after the absent-tool refusals, because linking
        tmux in earlier would make those refusals meaningless. What's
        still absent is everything else: no Herdr, no systemctl, no
        suite variable, and a ``claude`` that exists only because PATH
        names it. Returns whether the walk ran.
        """
        phase = "interactive (real tmux, fake harness on PATH)"
        tmux = shutil.which("tmux")
        if tmux is None:
            self.uncovered(
                "interactive-fake-harness",
                "this host has no tmux, so the eval can't stage a "
                "terminal backend at all. PATH names the harness now "
                "and a unit test pins that resolution, but an eval "
                "that didn't start a pane shouldn't claim a pane "
                "walk; the gap here is the host, not the seam.")
            return False
        link = self.root / "sysbin/tmux"
        if not link.exists() and not link.is_symlink():
            link.symlink_to(tmux)
        registry = self.root / "interactive-registry"
        backend = ("--term-backend", "tmux", "--tmux-socket", TMUX_SOCKET)
        try:
            started = as_mapping(self.json_run(
                phase, "start", *backend, "start", "worker", "--cwd",
                str(self.work), "--harness", "claude", "--effort",
                "high", BYPASS, "--no-edges", "--startup-timeout", "60",
                registry=registry, interactive=True),
                phase, "start", "start")
            require(started.get("adapter") == "tmux"
                    and started.get("backend") == "tmux"
                    and started.get("agent_status") == "idle"
                    and started.get("probe_error") is None,
                    phase, "start",
                    f"the interactive start isn't an idle tmux lane: {started!r}")
            pane = started.get("pane_id")
            require(isinstance(pane, str) and pane.startswith("%"),
                    phase, "pane", f"no tmux pane was recorded: {pane!r}")
            # The decisive check. A walk that quietly launched the
            # host's harness would pass every screen assertion below
            # that a real harness happens to satisfy, so the pinned
            # process itself has to name this eval's fake.
            identity = as_mapping(started.get("harness_identity"),
                                  phase, "identity", "harness_identity")
            pid = identity.get("pid")
            require(isinstance(pid, int) and pid > 0, phase, "identity",
                    f"no harness process was pinned: {identity!r}")
            cmdline = Path(f"/proc/{pid}/cmdline").read_bytes()
            require(str(self.root / "bin/claude").encode() in cmdline,
                    phase, "path-seam",
                    "the pinned harness isn't the fake on PATH: "
                    + cmdline.replace(b"\0", b" ").decode(
                        "utf-8", errors="replace"))
            listed = self.json_run(phase, "list", *backend, "list",
                                   registry=registry, interactive=True)
            require(isinstance(listed, list) and len(listed) == 1
                    and as_mapping(listed[0], phase, "list",
                                   "list row").get("name") == "worker",
                    phase, "list", f"list doesn't show the lane: {listed!r}")
            sent = as_mapping(self.json_run(
                phase, "send", *backend, "send", "worker",
                "hello interactive core", registry=registry,
                interactive=True), phase, "send", "send")
            require(sent.get("outcome") == "delivered", phase, "send",
                    f"an idle pane send wasn't delivered: {sent!r}")
            screens: list[str] = []

            def answered() -> bool:
                screens[:] = [self.run(
                    phase, "read", *backend, "read", "worker",
                    registry=registry, interactive=True).stdout]
                return "done: hello interactive core" in screens[0]

            self.wait_for(phase, "read", "the fake's answer on screen",
                          answered)
            require("fake harness ready" in screens[0], phase, "read",
                    f"the screen isn't the fake's: {screens[0]!r}")
            status = as_mapping(self.json_run(
                phase, "status", *backend, "status", "worker",
                registry=registry, interactive=True),
                phase, "status", "status")
            require(status.get("lifecycle") == "running"
                    and status.get("pane_id") == pane, phase, "status",
                    f"status doesn't describe the pane lane: {status!r}")
            doctor = as_mapping(self.json_run(
                phase, "doctor", *backend, "doctor", registry=registry,
                interactive=True), phase, "doctor", "doctor")
            require(doctor.get("clean") is True, phase, "doctor",
                    f"doctor isn't clean over the pane record: {doctor!r}")
            stopped = as_mapping(self.json_run(
                phase, "stop", *backend, "stop", "worker",
                registry=registry, interactive=True),
                phase, "stop", "stop")
            require(stopped.get("pane_closed") is True, phase, "stop",
                    f"stop didn't close the pane: {stopped!r}")
            require(self.json_run(phase, "list-after", *backend, "list",
                                  registry=registry,
                                  interactive=True) == [],
                    phase, "list-after", "the stopped lane still lists")
        finally:
            # tmux leaves its socket file behind when the last pane
            # closes. The eval created that server, so the eval ends
            # it and takes the socket with it rather than teaching the
            # tree check to wave sockets through.
            if link.exists():
                self.tmux_command("kill-server")
            for socket_dir in (self.root / "tmp").glob("tmux-*"):
                shutil.rmtree(socket_dir, ignore_errors=True)
        self.wait_for(phase, "no-processes", "the pane and server to exit",
                      lambda: not leftover_processes(self.root))
        print(f"{phase}: PASS — {tmux} linked in only after the "
              "absent-tool refusals, and the lane that started ran "
              "this eval's own fake from PATH, proved from the pinned "
              "process in /proc rather than from the screen. Send "
              "delivered, read showed the fake's answer, doctor was "
              "clean, and stop closed the pane with no process left.")
        return True

    def stage_fixture(self, phase: str, source: Path,
                      manifest: dict[str, object]) -> Path:
        """Copy one fixture into the eval root, paths repointed.

        The manifest's hashes vouch for the committed files first,
        because a fixture somebody edited by hand would test the edit.
        Empty directories and file modes come from the manifest too,
        since git keeps neither, and the placeholder root becomes the
        staging root in paths and contents alike, so a record still
        points at a working directory that exists and history still
        finds the transcript the fake harness wrote.
        """
        declared = manifest_mapping(manifest, "files", phase)
        on_disk = {name for name, kind in tree_entries(source).items()
                   if kind == "file" and name != "manifest.json"}
        require(on_disk == set(declared), phase, "manifest",
                f"the fixture and its manifest disagree: "
                f"only on disk {sorted(on_disk - set(declared))}, only "
                f"declared {sorted(set(declared) - on_disk)}")
        texts: dict[str, str] = {}
        for name in sorted(declared):
            data = (source / name).read_bytes()
            entry = as_mapping(declared[name], phase, "manifest", name)
            require(hashlib.sha256(data).hexdigest()
                    == entry.get("sha256"), phase, "manifest",
                    f"{name} isn't the file the capture recorded")
            texts[name] = data.decode("utf-8")
        leaks = fixture_leaks(texts, ())
        require(not leaks, phase, "redaction", "; ".join(leaks))
        staged = self.root / "old" / source.name
        (staged / "work").mkdir(parents=True)
        for name, mode in sorted(manifest_mapping(
                manifest, "directories", phase).items()):
            directory = staged / staged_text(name, staged)
            directory.mkdir(parents=True, exist_ok=True)
            if isinstance(mode, int):
                directory.chmod(mode)
        for name, text in texts.items():
            target = staged / staged_text(name, staged)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(staged_text(text, staged), encoding="utf-8")
            mode = as_mapping(declared[name], phase, "manifest",
                              name).get("mode")
            if isinstance(mode, int):
                target.chmod(mode)
        return staged

    def old_record_fixture(self, source: Path) -> str:
        """Read one released binary's registry with today's binary."""
        manifest = as_mapping(parse_json(
            (source / "manifest.json").read_text(encoding="utf-8"),
            "old records", "manifest"), "old records", "manifest",
            "manifest")
        binary = manifest_mapping(manifest, "binary", "old records")
        version = str(binary.get("version"))
        phase = f"old records ({version})"
        observed = manifest_mapping(manifest, "observations", phase)
        worker = as_mapping(observed.get("worker"), phase, "manifest",
                            "worker")
        reviewer = as_mapping(observed.get("reviewer"), phase,
                              "manifest", "reviewer")
        staged = self.stage_fixture(phase, source, manifest)
        self.staged_old.append((version, staged))
        registry = staged / "registry"
        home = staged / "home"
        before = tree_hashes(staged)
        first_record = len(self.records)

        listed = self.json_run(phase, "list", "list", registry=registry,
                               home=home)
        require(isinstance(listed, list) and len(listed) == 1,
                phase, "list",
                f"list doesn't show exactly the live lane: {listed!r}")
        row = as_mapping(listed[0] if isinstance(listed, list) else None,
                         phase, "list", "list row")
        require(row.get("name") == "worker"
                and row.get("session") == worker.get("session"),
                phase, "list", f"the listed lane isn't the worker: {row!r}")
        status = as_mapping(self.json_run(
            phase, "status", "status", "worker", registry=registry,
            home=home), phase, "status", "status")
        queue = as_mapping(status.get("queue_state"), phase, "status",
                           "queue_state")
        require(status.get("standing") is True
                and status.get("agent_status") == "dead"
                and status.get("lifecycle") == "running"
                and status.get("session") == worker.get("session")
                and status.get("cwd") == str(staged / "work")
                and queue.get("pending") == 1
                and queue.get("failed") == 0, phase, "status",
                "the standing lane whose wrapper died doesn't read "
                f"back as itself: {status!r}")
        # The old binary accepted --pinned and dropped it, in every
        # capture. Today's binary mustn't invent the boolean back.
        require(not status.get("pinned"), phase, "pinned",
                f"status claims a pinned lane the record hasn't got: "
                f"{status.get('pinned')!r}")
        declared_queue = as_mapping(observed.get("queue"), phase,
                                    "manifest", "queue")
        for key, directory in (
                ("worker_processed", "agents/worker/queue/processed"),
                ("worker_pending", "agents/worker/queue/inbox.v2")):
            kept = sorted((registry / directory).iterdir())
            require(len(kept) == declared_queue.get(key), phase, "queue",
                    f"{directory} holds {len(kept)}, not "
                    f"{declared_queue.get(key)}")
        pending_file = next((registry
                             / "agents/worker/queue/inbox.v2").iterdir())
        require("still pending at capture" in pending_file.read_text(
            encoding="utf-8"), phase, "queue",
            "the pending prompt isn't the one the capture queued")
        tail = self.run(phase, "tail", "tail", "worker",
                        registry=registry, home=home).stdout
        require("hello core" in tail
                and "queued behind the turn" in tail, phase, "tail",
                f"the old event log doesn't read back: {tail!r}")
        doctor_proc = self.run(phase, "doctor", "doctor",
                               registry=registry, home=home, expect=None)
        doctor = as_mapping(parse_json(doctor_proc.stdout, phase,
                                       "doctor"), phase, "doctor",
                            "doctor")
        records = doctor.get("records")
        findings = (as_mapping(records[0], phase, "doctor", "record")
                    .get("findings")
                    if isinstance(records, list) and len(records) == 1
                    else None)
        require(doctor_proc.returncode == 1
                and doctor.get("clean") is False
                and findings == ["wrapper-not-running"], phase, "doctor",
                f"doctor exited {doctor_proc.returncode} over the old "
                f"registry, and its only honest complaint is the dead "
                f"wrapper: {doctor!r} {doctor_proc.stderr!r}")

        # The archived lane said DONE: and then an operator stopped it.
        # Neither fact finishes anything, and the record has to stay
        # revivable rather than getting promoted by a reader.
        history = as_mapping(self.json_run(
            phase, "history", "history", "reviewer", "--json",
            registry=registry, home=home), phase, "history", "history")
        entries = history.get("entries")
        require(isinstance(entries, list) and len(entries) == 2
                and history.get("problems") == [], phase, "history",
                f"the archived lane's lineage doesn't read back: "
                f"{history!r}")
        shapes = [as_mapping(entry, phase, "history", "entry")
                  for entry in entries] if isinstance(entries, list) else []
        require([entry.get("status") or entry.get("reason")
                 for entry in shapes] == ["stopped", "stopped"]
                and all(entry.get("session") == reviewer.get("session")
                        for entry in shapes), phase, "history",
                f"the archived lane isn't simply stopped: {shapes!r}")
        transcript = shapes[0].get("transcript") if shapes else None
        require(isinstance(transcript, str)
                and Path(transcript).is_file(), phase, "history",
                f"history points at no transcript: {transcript!r}")
        archive = registry / str(reviewer.get("archive", "")).removeprefix(
            "registry/")
        archived = as_mapping(parse_json(
            (archive / "agent.json").read_text(encoding="utf-8"),
            phase, "archive"), phase, "archive", "archived record")
        require(archived.get("lifecycle") == "stopped",
                phase, "archive",
                f"the archived record changed state: {archived!r}")
        plan = as_mapping(self.json_run(
            phase, "revive-dry-run", "revive", "reviewer", "--archived",
            "--dry-run", registry=registry, home=home),
            phase, "revive-dry-run", "revive plan")
        native = as_mapping(plan.get("native_session"), phase,
                            "revive-dry-run", "native_session")
        require(plan.get("action") == "revive"
                and native.get("value") == reviewer.get("session"),
                phase, "revive-dry-run",
                f"the archived lane has no revive plan: {plan!r}")
        answers: list[object] = [listed, status, doctor, history, plan]

        pinned_note = "no pinned record was captured"
        if (staged / "pinned-registry").is_dir():
            pinned_registry = staged / "pinned-registry"
            # This record's own launch error names the missing Herdr,
            # which isn't today's binary warning about an absent tool.
            pane_list = self.json_run(phase, "pinned-list", "list",
                                      registry=pinned_registry, home=home,
                                      ordinary=False)
            pane = as_mapping(self.json_run(
                phase, "pinned-status", "status", "pane",
                registry=pinned_registry, home=home, ordinary=False),
                phase, "pinned-status", "status")
            require(isinstance(pane_list, list) and len(pane_list) == 1
                    and pane.get("pinned") is True
                    and pane.get("lifecycle") == "launch_failed"
                    and pane.get("mode") == "interactive",
                    phase, "pinned-status",
                    "the one lane the old binary did pin doesn't read "
                    f"back pinned: {pane!r}")
            # Doctor won't run here, and the eval says so with the
            # refusal instead of quietly skipping the verb.
            refused = self.run(phase, "pinned-doctor", "doctor",
                               registry=pinned_registry, home=home,
                               ordinary=False, expect=None)
            require(refused.returncode == 69
                    and "Herdr executable not found" in refused.stderr,
                    phase, "pinned-doctor",
                    f"doctor over a pane record exited "
                    f"{refused.returncode}: {refused.stderr!r}")
            answers += [pane_list, pane]
            pinned_note = ("the pinned pane record listed and read back "
                           "pinned, with doctor refusing it by name "
                           "(exit 69, no Herdr here)")

        claimed = [key for answer in answers
                   for key in assignment_keys(answer)]
        require(not claimed, phase, "assignment",
                f"a pre-assignment record acquired assignment fields: "
                f"{claimed}")
        said = "\n".join(record.stdout + record.stderr
                         for record in self.records[first_record:])
        demanded = [phrase for phrase in MIGRATION_PHRASES
                    if phrase in said.lower()]
        require(not demanded, phase, "migration",
                f"a read demanded a migration: {demanded}")
        rewritten, added = fixture_changes(before, tree_hashes(staged))
        require(not rewritten, phase, "in-place",
                f"reading rewrote files the old binary wrote: "
                f"{rewritten}")
        locks = [name for name in added if not name.endswith(".lock")]
        require(not locks, phase, "in-place",
                f"reading added more than lock files: {added}")
        print(f"{phase}: PASS — commit "
              f"{str(binary.get('commit'))[:12]}, captured by running "
              "that binary, and today it lists, statuses, tails and "
              "doctors in place: the standing worker is dead with one "
              "prompt still pending and four processed, the archived "
              "reviewer stays stopped with a revive plan, no answer "
              "carries an assignment field, nothing asked for a "
              "migration, and no captured file changed"
              + (f" (today added {', '.join(added)})" if added else "")
              + f". In the same fixture {pinned_note}.")
        return version

    def old_records(self) -> None:
        """Every captured registry, before tmux joins PATH."""
        source = self.old_records_source
        fixtures = (sorted(
            (path for path in source.iterdir()
             if (path / "manifest.json").is_file()),
            key=lambda path: tuple(
                int(part) if part.isdigit() else 0
                for part in path.name.split(".")))
            if source.is_dir() else [])
        if not fixtures:
            self.uncovered(
                "old-record-fixtures",
                f"{source} holds no captured registry, so this run "
                "read only records today's binary wrote itself. "
                "Capture real records per release with "
                "--capture-old-record, then read them here.")
            return
        versions = [self.old_record_fixture(fixture)
                    for fixture in fixtures]
        self.uncovered(
            "old-interactive-records",
            "no old pane ever launched in these fixtures. The clean "
            "environment has neither Herdr nor tmux, so both starts "
            "refused, and linking the host's tmux in wouldn't have "
            "helped: the old binaries resolve an interactive harness "
            "from fixed install locations rather than PATH, so a pane "
            "walk would have launched whatever real harness the "
            "capturing host had, or none. What the fixtures do hold is "
            "the launch_failed record each old binary retained, which "
            "is also the only record of theirs that carries pinned, "
            "since every one of them accepted a headless --pinned and "
            "dropped it. Doctor over that registry refuses without "
            "Herdr, so the pane half is listed and statussed, never "
            "doctored.")
        print(f"old records: PASS — {len(versions)} released "
              f"registries read in place ({', '.join(versions)}), "
              "each with its standing lane, pending and processed "
              "queue, archived lane and pinned pane record.")

    def capture_old_record(self, out: Path,
                           snapshot_built_at: str | None) -> None:
        """Run one old binary for real and keep what it wrote.

        The walk is the core eval's own small product, in the same
        clean environment and against the same fake, because a fixture
        captured some other way would carry the capturing host's
        configuration instead of the binary's behaviour. It stops in
        the middle of things on purpose. The reviewer said ``DONE:``
        and an operator stopped it, the worker is standing with a turn
        held open and a prompt queued behind it, and then the wrapper
        and the harness get SIGKILL, so the registry is the one a crash
        leaves behind rather than a tidy shutdown nobody needs to
        migrate. The pane start runs too and refuses, since the
        ``launch_failed`` record it retains is the only pinned record
        these binaries write.
        """
        phase = "capture (an old binary, for real)"
        require(not out.exists() or not any(out.iterdir()), phase, "out",
                f"{out} isn't empty")
        captured_at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        self.setup()
        version_output = self.run(phase, "version", "--version", bare=True,
                                  ordinary=False).stdout.splitlines()
        started = as_mapping(parse_json(
            self.start_headless(phase, "start", "worker",
                                "--pinned").stdout, phase, "start"),
            phase, "start", "start")
        self.start_headless(phase, "start-reviewer", "reviewer")
        record = as_mapping(parse_json(
            (self.registry / "agents/worker/agent.json").read_text(
                encoding="utf-8"), phase, "record"), phase, "record",
            "record")
        pinned_status = self.status(phase, "status")
        self.run(phase, "list", "list")
        self.run(phase, "set-standing", "set", "worker", "--standing")
        self.json_run(phase, "send", "send", "worker", "hello core")
        self.wait_tail(phase, "tail", "hello core")
        self.json_run(phase, "send-reviewer", "send", "reviewer",
                      "hello reviewer")
        self.wait_tail(phase, "tail-reviewer", "hello reviewer",
                       "reviewer")
        self.json_run(phase, "hold", "send", "worker", "HOLD-TURN please")
        self.wait_for(phase, "held", "the fake to hold its turn",
                      lambda: (self.root / "fakes/held-turn").is_file())
        queued = as_mapping(self.json_run(
            phase, "queue", "send", "worker", "queued behind the turn",
            "--queue-only"), phase, "queue", "queued send")
        require(queued.get("outcome") == "pending", phase, "queue",
                f"the send behind a turn wasn't pending: {queued!r}")
        (self.root / "fakes/release").touch()
        self.wait_tail(phase, "queued-delivered", "queued behind the turn")
        self.wait_for(phase, "idle-again", "worker to go idle",
                      lambda: self.status(phase, "idle-again").get(
                          "agent_status") == "idle")
        self.json_run(phase, "done", "send", "reviewer", "SAY-DONE")
        self.wait_tail(phase, "done", "DONE: fake says", "reviewer")
        self.wait_for(phase, "reviewer-idle", "reviewer to go idle",
                      lambda: self.status(phase, "reviewer-idle",
                                          "reviewer").get(
                                              "agent_status") == "idle")
        self.json_run(phase, "stop-reviewer", "stop", "reviewer")
        self.run(phase, "list-after-stop", "list")
        doctor = self.run(phase, "doctor", "doctor", ordinary=False,
                          expect=None)

        pane_args = ("start", "pane", "--cwd", str(self.work),
                     "--harness", "claude", "--effort", "high", BYPASS,
                     "--pinned", "--startup-timeout", "5")
        pane = self.run(phase, "pinned-pane", *pane_args,
                        registry=self.root / "pinned-registry",
                        ordinary=False, expect=None)
        tmux_attempt = self.run(
            phase, "tmux-pane", "start", "pane", "--term-backend", "tmux",
            *pane_args[2:], registry=self.root / "tmux-attempt-registry",
            ordinary=False, expect=None)

        (self.root / "fakes/release").unlink()
        (self.root / "fakes/held-turn").unlink()
        self.json_run(phase, "hold-again", "send", "worker",
                      "HOLD-TURN again")
        self.wait_for(phase, "held-again", "the fake to hold again",
                      lambda: (self.root / "fakes/held-turn").is_file())
        pending = as_mapping(self.json_run(
            phase, "pending", "send", "worker",
            "still pending at capture", "--queue-only"),
            phase, "pending", "queued send")
        require(pending.get("outcome") == "pending", phase, "pending",
                f"the last prompt wasn't pending: {pending!r}")
        self.status(phase, "final-status")
        killed = []
        for line in leftover_processes(self.root):
            pid = int(line.split(":", 1)[0].split()[1])
            os.kill(pid, signal.SIGKILL)
            killed.append(Path(line.split(": ", 1)[1].split()[0]).name)
        self.wait_for(phase, "no-processes", "the killed wrapper to go",
                      lambda: not leftover_processes(self.root))
        require(isinstance(started.get("session"), str), phase, "start",
                f"start named no session: {started!r}")
        self.write_fixture(out, snapshot_built_at, captured_at,
                           version_output, doctor=doctor, pane=pane,
                           tmux_attempt=tmux_attempt, record=record,
                           pinned_status=pinned_status, killed=killed)

    def write_fixture(self, out: Path, snapshot_built_at: str | None,
                      captured_at: str, version_output: list[str], *,
                      doctor: subprocess.CompletedProcess[str],
                      pane: subprocess.CompletedProcess[str],
                      tmux_attempt: subprocess.CompletedProcess[str],
                      record: dict[str, object],
                      pinned_status: dict[str, object],
                      killed: list[str]) -> None:
        """Redact what the capture left and write it with its manifest."""
        phase = "capture (an old binary, for real)"
        roots = [("registry", self.registry),
                 ("home/.claude", self.root / "home/.claude")]
        pane_record = (self.root
                       / "pinned-registry/agents/pane/agent.json")
        if pane_record.is_file():
            roots.append(("pinned-registry", self.root / "pinned-registry"))
        texts: dict[str, str] = {}
        directories: dict[str, int] = {}
        modes: dict[str, int] = {}
        omitted: list[str] = []
        for label, root in roots:
            # The registry root's own mode matters most: agentctl
            # refuses a registry other people can write to.
            directories[label] = stat.S_IMODE(root.stat().st_mode)
            for name, kind in sorted(tree_entries(root).items()):
                whole = f"{label}/{name}"
                path = root / name
                if kind == "dir":
                    directories[whole] = stat.S_IMODE(path.stat().st_mode)
                elif kind == "file":
                    texts[whole] = path.read_text(encoding="utf-8")
                    modes[whole] = stat.S_IMODE(path.stat().st_mode)
                else:
                    # The dead control socket is the one thing git can't
                    # keep and a reader wouldn't want: today's binary
                    # removes a stale one itself, so keeping the shape
                    # of it would only teach the eval to forgive a
                    # mutation.
                    omitted.append(f"{whole} ({kind})")
        needles = redaction_needles(self.root)
        # Directory names carry tokens and encoded paths too, so they
        # go through the same call and the same mapping as the files.
        combined, counts = redact_fixture(
            {**texts, **{name: "" for name in directories}},
            self.root, needles)
        keys = list(combined)
        renamed = dict(zip(texts, keys))
        redacted = {renamed[name]: combined[renamed[name]]
                    for name in texts}
        directories = {keys[len(texts) + index]: mode
                       for index, mode in enumerate(directories.values())}
        omitted = [placeholder_text(name, self.root) for name in omitted]
        for name, text in texts.items():
            shape = text_shape(name, text)
            if shape is not None:
                require(shape == text_shape(renamed[name],
                                            redacted[renamed[name]]),
                        phase, "redaction",
                        f"redacting {name} changed its parsed shape")
        leaks = fixture_leaks({**redacted,
                               **{name: "" for name in directories}},
                              needles)
        require(not leaks, phase, "redaction", "; ".join(leaks))

        def captured(name: str) -> dict[str, object]:
            return as_mapping(parse_json(redacted[name], phase, "record"),
                              phase, "record", name)

        worker = captured("registry/agents/worker/agent.json")
        archives = sorted(name for name in redacted
                          if name.startswith("registry/archive/")
                          and name.endswith("/agent.json"))
        require(len(archives) == 1, phase, "archive",
                f"the capture archived {archives}")
        archive = archives[0].removesuffix("/agent.json")
        reviewer = captured(archives[0])

        def session(agent: dict[str, object]) -> object:
            return as_mapping(agent.get("headless"), phase, "record",
                              "headless").get("session")

        def count(prefix: str) -> int:
            return len([name for name in redacted
                        if name.startswith(prefix)])

        def refusal(proc: subprocess.CompletedProcess[str],
                    registry: str) -> dict[str, object]:
            path = self.root / registry / "agents/pane/agent.json"
            left = (as_mapping(parse_json(
                path.read_text(encoding="utf-8"), phase, "pane"),
                phase, "pane", "pane record") if path.is_file() else {})
            return {"exit": proc.returncode,
                    "stderr": placeholder_text(proc.stderr.strip(),
                                               self.root),
                    "record_retained": bool(left),
                    "pinned": left.get("pinned"),
                    "lifecycle": left.get("lifecycle")}

        version = (version_output[0].removeprefix("agentctl ")
                   if version_output else "unknown")
        commit = next((line.removeprefix("commit ")
                       for line in version_output
                       if line.startswith("commit ")), None)
        doctor_clean: object = None
        if doctor.stdout.strip():
            doctor_clean = as_mapping(
                parse_json(doctor.stdout, phase, "doctor"), phase,
                "doctor", "doctor").get("clean")
        manifest: dict[str, object] = {
            "schema": "agentctl-core-eval-old-record/v1",
            "captured_at": captured_at,
            "binary": {
                "version": version,
                "commit": commit,
                "sha256": hashlib.sha256(
                    self.binary.read_bytes()).hexdigest(),
                "snapshot_built_at": snapshot_built_at,
                "version_output": version_output,
            },
            "environment": (
                "the core eval's clean environment: allowlisted HOME, "
                "XDG and TMPDIR, PATH holding the copied binary, the "
                "fake stream-json claude and linked system basics, and "
                "none of " + ", ".join(ABSENT_TOOLS)),
            "commands": [
                {"registry": placeholder_text(entry.registry, self.root),
                 "args": [placeholder_text(arg, self.root)
                          for arg in entry.args],
                 "exit": entry.returncode,
                 "stderr": placeholder_text(entry.stderr.strip(),
                                            self.root)}
                for entry in self.records],
            "observations": {
                "worker": {"session": session(worker),
                           "standing": worker.get("standing"),
                           "lifecycle": worker.get("lifecycle")},
                "reviewer": {"session": session(reviewer),
                             "archive": archive,
                             "lifecycle": reviewer.get("lifecycle"),
                             "said_done_before_stop": True},
                "headless_pinned": {
                    "flag": "--pinned on start, exit 0",
                    "record": record.get("pinned", "absent"),
                    "status": pinned_status.get("pinned", "absent")},
                "doctor_at_capture": {
                    "exit": doctor.returncode, "clean": doctor_clean,
                    "stderr": placeholder_text(doctor.stderr.strip(),
                                               self.root)},
                "queue": {
                    "worker_processed": count(
                        "registry/agents/worker/queue/processed/"),
                    "worker_pending": count(
                        "registry/agents/worker/queue/inbox.v2/"),
                    "pending_text": "still pending at capture",
                    "reviewer_processed": count(
                        archive + "/queue/processed/")},
                "pinned_pane": {**refusal(pane, "pinned-registry"),
                                "kept": "pinned-registry/"
                                if pane_record.is_file() else None},
                "tmux_attempt": {
                    **refusal(tmux_attempt, "tmux-attempt-registry"),
                    "kept": None,
                    "why_not_kept": (
                        "the same launch_failed shape with tmux in the "
                        "backend field; the fixtures keep one pinned "
                        "pane record and name this refusal instead of "
                        "carrying a second copy")},
                "wrapper_end": (
                    "SIGKILL to " + ", ".join(killed)
                    + " with a turn held open and a prompt queued, so "
                    "the event index may lag the event log exactly as "
                    "a crash leaves it"),
            },
            "redaction": {
                "placeholder_root": FIXTURE_PLACEHOLDER_ROOT,
                "rules": counts,
                "what_went": (
                    "the capture root and its encoded form in paths "
                    "and contents, sender headers, session and input "
                    "uuids and the boot id, pids in fields and in token "
                    "and queue ids, executable device and inode and "
                    "process start ticks, lineage line ids, argument "
                    "digests, and the host and user names; one real "
                    "value maps to one fixture value everywhere, and "
                    "every JSON file kept its parsed shape"),
                "what_stayed": (
                    "formatting, key order, float spellings, real "
                    "capture timestamps, the binary's commit in the "
                    "event log, prompts, and every field the binary "
                    "chose to write or leave out"),
                "omitted": omitted,
            },
            "directories": directories,
            "files": {name: {"sha256": hashlib.sha256(
                                  text.encode()).hexdigest(),
                              "mode": modes[original]}
                      for (original, name), text
                      in zip(renamed.items(), redacted.values())},
        }
        written = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
        leaks = fixture_leaks({"manifest.json": written}, needles)
        require(not leaks, phase, "redaction", "; ".join(leaks))
        out.mkdir(parents=True, exist_ok=True)
        for name in directories:
            (out / name).mkdir(parents=True, exist_ok=True)
        for name, text in redacted.items():
            target = out / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8")
        (out / "manifest.json").write_text(written, encoding="utf-8")
        print(f"{phase}: PASS — agentctl {version} "
              f"({str(commit)[:12]}) wrote {len(redacted)} files in "
              f"{len(directories)} directories under {out}; redaction "
              f"{counts}, omitted {omitted or 'nothing'}, doctor at "
              f"capture exited {doctor.returncode}, and the pane "
              f"start exited {pane.returncode}.")

    def mb_run(self, phase: str, step: str, *args: str,
               lane: str | None = None, bare: bool = False,
               expect: int | None = 0) -> subprocess.CompletedProcess[str]:
        """One mb call in the clean environment, actor only when named."""
        argv = [str(self.mb)]
        if not bare:
            argv += ["--mb-beads-dir", str(self.store)]
        argv += list(args)
        environment = clean_environment(self.root)
        if lane is not None:
            environment = {**environment,
                           "MB_ASSIGNMENT_REGISTRY": "eval-registry",
                           "MB_ASSIGNMENT_LANE": lane,
                           "MB_ASSIGNMENT_GENERATION_DIGEST":
                               f"sha256:eval-{lane}"}
        try:
            proc = subprocess.run(
                argv, cwd=self.work, env=environment, capture_output=True,
                text=True, check=False, timeout=COMMAND_TIMEOUT_SECONDS)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise EvalFailure(phase, step,
                              f"{shlex.join(argv)} didn't run: {exc}") from exc
        if expect is not None and proc.returncode != expect:
            raise EvalFailure(
                phase, step,
                f"{shlex.join(argv)} exited {proc.returncode}, expected "
                f"{expect}\nstdout: {proc.stdout}\nstderr: {proc.stderr}")
        return proc

    def roster(self, phase: str, step: str, registry: Path | None = None,
               home: Path | None = None) -> dict[str, object]:
        """The reporting roster, through its own CLI in the clean tree."""
        script = Path(__file__).resolve().with_name("suite10_reporting.py")
        argv = [str(self.root / "sysbin/python3"), str(script),
                "--agentctl", str(self.binary),
                "--registry", str(registry or self.registry),
                "--registry-id", "eval-registry",
                "--mb", str(self.mb), "--store", str(self.store), "--json"]
        environment = clean_environment(self.root)
        if home is not None:
            environment = {**environment, "HOME": str(home)}
        try:
            proc = subprocess.run(
                argv, cwd=self.work, env=environment, capture_output=True,
                text=True, check=False, timeout=COMMAND_TIMEOUT_SECONDS)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise EvalFailure(phase, step,
                              f"the roster didn't run: {exc}") from exc
        require(proc.returncode == 0, phase, step,
                f"the roster exited {proc.returncode}: "
                f"{proc.stdout}{proc.stderr}")
        roster = as_mapping(parse_json(proc.stdout, phase, step), phase,
                            step, "roster")
        require(roster.get("level") == "reporting"
                and roster.get("acted") is False, phase, step,
                f"the roster doesn't say it acted on nothing: {roster!r}")
        findings = roster.get("findings")
        require(isinstance(findings, list) and all(
            as_mapping(f, phase, step, "finding").get("acted") is False
            for f in findings), phase, step,
            "a finding claims an action, and reporting doesn't act")
        return roster

    def reporting_fixtures(self, phase: str) -> None:
        """Old registries arrive unknown too, before anything dispatches."""
        if not self.staged_old:
            return
        seen = 0
        for version, staged in self.staged_old:
            registries = [staged / "registry"]
            if (staged / "pinned-registry").is_dir():
                registries.append(staged / "pinned-registry")
            for registry in registries:
                before = tree_hashes(registry / "archive") \
                    if (registry / "archive").is_dir() else {}
                roster = self.roster(phase, f"old-{version}-{registry.name}",
                                     registry=registry,
                                     home=staged / "home")
                counts = roster_counts(roster)
                agents = roster_agents(roster)
                require(counts.get("known") == 0
                        and counts.get("assignments") == 0
                        and bool(agents)
                        and all(a.get("classification") in
                                ("unknown", "archived-unknown")
                                and a.get("assignments") == []
                                for a in agents),
                        phase, f"old-{version}",
                        f"a {version} registry didn't arrive unknown: "
                        f"{roster!r}")
                after = tree_hashes(registry / "archive") \
                    if (registry / "archive").is_dir() else {}
                require(before == after, phase, f"old-{version}-archives",
                        "the roster rewrote an archived record")
                seen += len(agents)
        print(f"reporting old records: PASS — {seen} agents across "
              f"{len(self.staged_old)} released registries and their "
              "pinned pane registries roster as unknown or "
              "archived-unknown, with no assignment, no finished lane, "
              "and no archived file changed by the reading.")

    def reporting(self) -> None:
        """Enable reporting in place, over what core already created.

        The core tree was judged before this runs, so nothing here can
        blur what core alone left behind. The sequence after that is
        the one section 8.3 asks for: core work arrives unknown, a
        manual revive is a finding rather than a refusal, the first
        assignment is dispatched by a person, and a manual stop over
        the live assignment still succeeds on core grounds.
        """
        phase = "reporting in place"
        assert self.source_mb is not None
        shutil.copy2(self.source_mb, self.mb)
        self.mb.chmod(0o755)
        # A store in the working directory the agents already used,
        # with a human issue in it before assignments arrive. Init
        # ignores --mb-beads-dir, so it runs bare here, as the layer
        # eval's does.
        self.mb_run(phase, "mb-init", "init", "--prefix", "eval", bare=True)
        self.mb_run(phase, "human-issue", "create",
                    "Human issue that stays", "--id", "eval-1",
                    "--description",
                    "DONE: hand-typed prose verifies nothing.")
        human_before = {name: data for name, data in
                        tree_hashes(self.store).items()
                        if name != "command_history.log"}
        refused = self.mb_run(phase, "core-store-refusal", "--json",
                              "assignment", "list", expect=None)
        require(refused.returncode != 0, phase, "core-store-refusal",
                "a core store listed assignments it hasn't got")
        self.mb_run(phase, "assignment-init", "--json", "assignment",
                    "init", "--partition", "eval-partition",
                    "--op", "op-eval-reporting-init",
                    "--coordinator-lane", "eval-registry/eval-coord")

        roster = self.roster(phase, "core-arrives-unknown")
        counts = roster_counts(roster)
        agents = roster_agents(roster)
        require(counts.get("assignments") == 0 and counts.get("known") == 0
                and counts.get("listed") == 0
                and counts.get("archived_unknown") == len(agents) >= 2
                and all(a.get("assignments") == [] for a in agents),
                phase, "core-arrives-unknown",
                f"core work didn't arrive unknown and unassigned: {roster!r}")
        require({"worker", "reviewer"} <= {str(a.get("name")) for a in agents}
                and set(roster_kinds(roster)) == {"archived-not-finished"},
                phase, "core-arrives-unknown",
                f"an archived core lane became something else: {roster!r}")
        print(f"{phase}: PASS — assignments opted in on the store in "
              "the agents' own working directory, and everything core "
              f"created arrives unknown and unassigned ({len(agents)} "
              "archived lanes, worker and reviewer among them, no "
              "assignment anywhere). An archived lane isn't finished, "
              "whatever its transcript said.")
        self.reporting_fixtures(phase)

        # A manual revive bypasses typed dispatch. Reporting calls
        # that a finding, which is the whole difference from strict.
        self.run(phase, "manual-revive", "revive", "worker", "--archived")
        roster = self.roster(phase, "manual-revive")
        by_name = {str(a.get("name")): a for a in roster_agents(roster)}
        require(by_name.get("worker", {}).get("presence") == "listed"
                and by_name.get("worker", {}).get("classification")
                == "unknown"
                and "unknown-agent" in roster_kinds(roster),
                phase, "manual-revive",
                f"a manual revive wasn't reported as unknown: {roster!r}")

        # The first assignment is one a person dispatched. Dispatch
        # alone names no lane, so the worker stays unknown beside a
        # queued assignment until the lane claims it.
        self.mb_run(phase, "dispatch", "assignment", "create",
                    "eval-reporting", "--op", "op-eval-reporting-create",
                    "--task-ref", "eval-1", "--role", "worker",
                    "--summary", "work dispatched after reporting arrived",
                    lane="eval-coord")
        roster = self.roster(phase, "dispatched-unclaimed")
        require("queued-assignment" in roster_kinds(roster)
                and roster_counts(roster).get("known") == 0,
                phase, "dispatched-unclaimed",
                f"an unclaimed dispatch adopted a lane: {roster!r}")
        self.mb_run(phase, "claim", "assignment", "claim",
                    "eval-reporting", "--op", "op-eval-reporting-claim",
                    lane="worker")
        roster = self.roster(phase, "claimed")
        worker = {str(a.get("name")): a
                  for a in roster_agents(roster)}.get("worker", {})
        matched = worker.get("assignments")
        require(worker.get("classification") == "known"
                and isinstance(matched, list) and len(matched) == 1
                and as_mapping(matched[0], phase, "claimed",
                               "matched").get("join") == "lane",
                phase, "claimed",
                f"the claimed core lane isn't known by lane: {roster!r}")
        status = self.status(phase, "status-after-claim")
        require(not assignment_keys(status), phase, "status-after-claim",
                "agentctl grew an assignment field because a journal "
                f"exists beside it: {assignment_keys(status)}")

        # Journal invariants are the one thing reporting does enforce.
        duplicate = self.mb_run(
            phase, "duplicate-claim", "assignment", "claim",
            "eval-reporting", "--op", "op-eval-reporting-duplicate",
            lane="reviewer", expect=None)
        require(duplicate.returncode != 0, phase, "duplicate-claim",
                "the journal accepted a second claim on live work")
        absolute = self.mb_run(
            phase, "absolute-ref", "assignment", "evidence",
            "eval-reporting", "--op", "op-eval-reporting-absolute",
            "--claim-generation", "1", "--kind", "log",
            "--ref", str(self.root / "fakes/inputs.log"),
            lane="worker", expect=None)
        require(absolute.returncode != 0
                and "absolute local path" in absolute.stderr,
                phase, "absolute-ref",
                f"an absolute reference was stored: {absolute.stderr!r}")
        self.mb_run(phase, "evidence", "assignment", "evidence",
                    "eval-reporting", "--op", "op-eval-reporting-evidence",
                    "--claim-generation", "1", "--kind", "log",
                    "--ref", "fakes/inputs.log", lane="worker")

        # Manual commands, on core grounds, over a live assignment.
        self.json_run(phase, "manual-send", "send", "worker",
                      "hello reporting")
        self.wait_tail(phase, "manual-tail", "hello reporting")
        self.wait_for(phase, "idle", "the worker to go idle",
                      lambda: self.status(phase, "idle").get(
                          "agent_status") == "idle")
        before = self.mb_run(phase, "show-before-stop", "--json",
                             "assignment", "show", "eval-reporting").stdout
        journal_before = tree_hashes(self.store / "assignments")
        self.json_run(phase, "manual-stop", "stop", "worker")
        self.wait_for(phase, "no-processes", "the wrapper to exit",
                      lambda: not leftover_processes(self.root))
        after = self.mb_run(phase, "show-after-stop", "--json",
                            "assignment", "show", "eval-reporting").stdout
        require(before == after
                and journal_before == tree_hashes(self.store / "assignments"),
                phase, "stop-moved-nothing",
                "a manual stop changed the assignment, and nothing "
                "outside the journal may act on it")
        again = self.run(phase, "stop-again", "stop", "worker",
                         ordinary=False, expect=None)
        require(again.returncode != 0
                and "assignment" not in (again.stdout + again.stderr).lower(),
                phase, "stop-again",
                "the second stop didn't refuse on core grounds alone: "
                f"{again.stdout}{again.stderr}")
        roster = self.roster(phase, "after-manual-stop")
        worker = {str(a.get("name")): a
                  for a in roster_agents(roster)}.get("worker", {})
        require(worker.get("presence") == "archived"
                and worker.get("classification") == "known"
                and "archived-under-live-assignment" in roster_kinds(roster),
                phase, "after-manual-stop",
                f"the disagreement isn't the finding: {roster!r}")

        human_after = {name: data for name, data in
                       tree_hashes(self.store).items()
                       if name not in ("command_history.log", "assignments")
                       and not name.startswith("assignments/")}
        require(human_before == human_after, phase, "human-untouched",
                "reporting changed a human issue or the core config")
        listing = self.mb_run(phase, "human-list", "--json", "list").stdout
        require("eval-reporting" not in listing and "eval-1" in listing,
                phase, "human-list",
                f"core list shows the wrong layer: {listing!r}")
        print("reporting manual commands: PASS — a manual revive was a "
              "finding, the first assignment was dispatched by a person "
              "and claimed by the core lane, and send and stop then "
              "succeeded over that live assignment on core grounds "
              "alone. The stop changed no journal byte, the roster "
              "shows the archived lane beside its live claim, a second "
              "claim and an absolute reference were refused at the "
              "journal's own door, and the human issue didn't move.")

    def uncovered_parts(self) -> None:
        self.uncovered(
            "fake-terminal-backend",
            "the suite ships fake Herdr scripts for narrow read paths "
            "(herdr_subagents_tui_read.rs and friends) and no stateful "
            "fake backend a start/send/read/stop walk can use. This "
            "eval's interactive walk therefore needs a real tmux on "
            "the host and says so when there isn't one, and the Rust "
            "tmux lifecycle test stays #[ignore]d as load-sensitive. "
            "Herdr itself isn't exercised here at all: a clean "
            "environment has no Herdr, and a custom pane harness must be "
            "an ELF image, so the script fake couldn't stand in for "
            "one even where Herdr is installed.")
        if self.source_mb is None:
            self.uncovered(
                "enabling-reporting-in-place",
                "this run named no mb binary, and agentctl itself still "
                "has no assignment subcommand, so nothing here enabled "
                "reporting over these registries. Run it again with "
                "--mb and the same eval opts a store in beside the "
                "agents, rosters everything core created as unknown, "
                "and stops a lane by hand over its live assignment. "
                "Core alone doesn't need that half, which is why it "
                "isn't the default.")
        else:
            self.uncovered(
                "explicit-backfill",
                "the journal hasn't got a backfill verb, so this eval "
                "didn't backfill anything. Dispatch facts carry no "
                "subject lane, no provenance and no asserted state, "
                "and a claim by the person doing the paperwork would "
                "name the wrong holder, so an ordinary dispatch "
                "dressed up as a backfill is a record the fold can't "
                "tell from code-watched work. What it wants is a typed "
                "act: a named actor, the registry and lane and "
                "generation it asserts, evidence pointers, provenance "
                "as backfilled in the facts themselves, and no "
                "auto-retire eligibility until a verified claim or a "
                "person's decision. Until then unknown lanes stay "
                "unknown, which is the honest answer.")
            self.uncovered(
                "reporting-beyond-the-roster",
                "the roster joins registries to assignments and "
                "reports disagreements, expired claims and the lanes "
                "strict would have retired. It doesn't read transcripts, "
                "so DONE: prose isn't checked against an assignment "
                "here, and there's no tracker summary projection, no "
                "outbox to a tracker, no slot facts and no timed "
                "escalation. Those are section 8.3's other reporting "
                "rows, and each one wants its own producer rather than "
                "a reader guessing at a file's meaning.")
        self.uncovered(
            "held-approval",
            "approvals listed none, but the fake emits no permission "
            "prompt, so approve and deny weren't exercised.")
        self.uncovered(
            "closed-network",
            "the eval hands over no credentials, proxies or suite "
            "variables and a local fake, but it doesn't block syscalls, "
            "so it can't claim a local command made no network call. "
            "That wants a namespace or a deny proxy in validation.")

    def ambience(self) -> None:
        accepted = accepted_tab_timer_warnings(self.records)
        if accepted:
            print("tab timer warning: ACCEPTED — a start with no "
                  "systemctl keeps the automatic timer's visible "
                  "degraded state, by decision: "
                  + " | ".join(accepted))
        ambience = missing_tool_ambience(self.records)
        if ambience:
            self.finding(
                "missing-tools-warn",
                "section 8.3 says a missing tool isn't worth a line "
                "from an ordinary command, and these lines came "
                "anyway: " + " | ".join(ambience))
        else:
            print("missing tools: PASS — no ordinary command mentioned "
                  "an absent tool beyond the accepted tab-timer "
                  "warning above, where one ran.")

    def core_tree(self) -> None:
        phase = "filesystem diff and processes"
        entries = tree_entries(self.root)
        problems = core_tree_problems(entries)
        require(not problems, phase, "tree", "; ".join(problems))
        leftovers = leftover_processes(self.root)
        require(not leftovers, phase, "processes", "; ".join(leftovers))
        registries = [name for name in entries
                      if any(name.startswith(r + "/") for r in REGISTRIES)]
        print(f"{phase}: PASS — {len(registries)} registry entries, the "
              "fakes' own files, the pane shell's history and an "
              "empty XDG/tmp tree apart from the fake transcript; no "
              "journal, assignments, "
              "tracker cache, unit, timer, socket or process left "
              "running.")

    def final_tree(self) -> None:
        # Core alone judges its tree and its ambience together. With
        # reporting, the core tree was judged at the boundary, before
        # a store could blur it, and this checks what reporting added.
        if self.source_mb is None:
            self.core_tree()
            self.ambience()
            return
        phase = "reporting filesystem diff"
        entries = tree_entries(self.root)
        problems = reporting_tree_problems(entries)
        require(not problems, phase, "tree", "; ".join(problems))
        leftovers = leftover_processes(self.root)
        require(not leftovers, phase, "processes", "; ".join(leftovers))
        self.ambience()
        print(f"{phase}: PASS — reporting added the mb binary and one "
              "store in the working directory, and nothing else. No "
              "service, timer, tracker cache, second journal, socket "
              "or process is left, and the core tree underneath still "
              "answers to the core rule.")

    def cleanup(self) -> None:
        """Best effort stop, so a failure doesn't leak a wrapper."""
        if (self.root / "fakes").is_dir():
            (self.root / "fakes/release").touch()
        if (self.root / "sysbin/tmux").exists():
            try:
                self.tmux_command("kill-server")
            except (OSError, subprocess.TimeoutExpired):
                pass
        if not self.binary.is_file():
            return
        for registry in (self.registry, self.root / "default-registry"):
            for name in ("worker", "reviewer"):
                try:
                    subprocess.run(
                        [str(self.binary), "--registry", str(registry),
                         "stop", name],
                        cwd=self.work, env=clean_environment(self.root),
                        capture_output=True, text=True, check=False,
                        timeout=30)
                except (OSError, subprocess.TimeoutExpired):
                    pass

    def run_all(self) -> None:
        try:
            self.setup()
            self.empty_registry()
            self.default_headless()
            session = self.headless_walk()
            self.stop_and_revive(session)
            self.optional_refusals()
            self.old_records()
            self.interactive_walk()
            if self.source_mb is not None:
                # The boundary first, while the tree is still core
                # alone. A store judged afterwards couldn't prove
                # core hadn't quietly wanted one all along.
                self.core_tree()
                self.reporting()
        except EvalFailure:
            self.cleanup()
            raise
        self.uncovered_parts()
        self.final_tree()
        label = "core+reporting" if self.source_mb is not None else "core"
        print(f"{label} map: {len(self.findings)} finding(s) "
              f"({', '.join(self.findings) or 'none'}); "
              f"{len(self.not_covered)} part(s) not covered "
              f"({', '.join(self.not_covered)}).")


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Clean-environment core eval for agentctl: the "
                    "headless small product for real against a fake "
                    "harness, optional refusals by name, and named "
                    "findings for what core shouldn't do yet.",
        epilog="Example: python3 scripts/agentctl_core_eval.py "
               "--agentctl ~/.local/bin/agentctl")
    parser.add_argument("--agentctl", required=True, type=Path,
                        help="path to the agentctl binary under test; CI "
                             "should name the distributed artifact")
    parser.add_argument("--root", type=Path,
                        help="temp root to use and keep (default: a fresh "
                             "temp directory, removed on success)")
    parser.add_argument("--strict-core", action="store_true",
                        help="exit 1 while any finding or uncovered part "
                             "remains, instead of reporting the map")
    parser.add_argument("--old-records", type=Path,
                        default=OLD_RECORDS_DEFAULT,
                        help="captured registries to read in place "
                             f"(default: {OLD_RECORDS_DEFAULT})")
    parser.add_argument("--mb", type=Path,
                        help="mb binary. Naming one adds the reporting "
                             "half: a store opted in beside the agents "
                             "core already created, the roster over "
                             "them and the old registries, and manual "
                             "commands over a live assignment. Without "
                             "it the eval is core alone and says so")
    parser.add_argument("--capture-old-record", type=Path,
                        help="run the binary as a capture instead, and "
                             "write the redacted fixture it leaves to "
                             "this directory; needs a short --root")
    parser.add_argument("--snapshot-built-at",
                        help="when the captured snapshot was built, as "
                             "its own snapshot.json spells it")
    args = parser.parse_args(argv)
    source = args.agentctl.expanduser().resolve()
    if not source.is_file():
        print(f"FAIL setup step agentctl-binary: {source} isn't a file",
              file=sys.stderr)
        return 1
    if args.capture_old_record is not None and args.root is None:
        print("FAIL setup step root: a capture needs a short --root, "
              "since its socket and its provenance both name it",
              file=sys.stderr)
        return 1
    if args.root is not None:
        root = args.root.expanduser().resolve()
        if root.exists() and any(root.iterdir()):
            print(f"FAIL setup step root: {root} isn't empty", file=sys.stderr)
            return 1
        root.mkdir(parents=True, exist_ok=True)
        keep = True
    else:
        root = Path(tempfile.mkdtemp(prefix="ace-"))
        keep = False
    source_mb = args.mb.expanduser().resolve() if args.mb else None
    if source_mb is not None and not source_mb.is_file():
        print(f"FAIL setup step mb-binary: {source_mb} isn't a file",
              file=sys.stderr)
        return 1
    if source_mb is not None and args.capture_old_record is not None:
        print("FAIL setup step mb: a capture runs one old binary in a "
              "core environment, so --mb has nothing to do there",
              file=sys.stderr)
        return 1
    evaluation = CoreEval(
        source_binary=source, root=root,
        old_records_source=args.old_records.expanduser().resolve(),
        source_mb=source_mb)
    try:
        if args.capture_old_record is not None:
            try:
                evaluation.capture_old_record(
                    args.capture_old_record.expanduser().resolve(),
                    args.snapshot_built_at)
            except EvalFailure:
                evaluation.cleanup()
                raise
            print(f"eval root kept: {root}")
            return 0
        evaluation.run_all()
    except EvalFailure as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        print(f"eval root kept for inspection: {root}", file=sys.stderr)
        return 1
    code = overall_exit(evaluation.findings, evaluation.not_covered,
                        args.strict_core)
    if code:
        print("strict core: findings or uncovered parts remain, so this "
              "isn't the core section 8.3 promises yet.", file=sys.stderr)
    if keep or code:
        print(f"eval root kept: {root}")
    else:
        shutil.rmtree(root)
    return code


if __name__ == "__main__":
    raise SystemExit(main())
