#!/usr/bin/env python3
"""Clean-environment core eval for agentctl (#3402, design section 8.3).

Section 8.3 says core is agentctl being useful on its own: no wrkslots,
minibeads, GitHub, tick-hub, merge queue or chat, no journal, no hidden
service, and no warnings about tools that aren't there. This eval walks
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
- Optional features asked for by name in a separate registry, so a
  retained launch-failed record can't pollute the core walk.

Three kinds of receipt come out, and they're not interchangeable.
``PASS`` means the eval watched the product do it. ``FINDING`` means
the product did something section 8.3 says core shouldn't do, with the
exact line it printed; today's binary warns about a missing Herdr
workspace on an ordinary headless start, reports a missing
``systemctl`` inside ``list`` and ``status``, and needs ``--detached``
before a headless start works at all without a systemd user manager.
``NOT-COVERED`` means the walk couldn't reach a part of the spec and
names the missing seam, starting with the interactive half: the tmux
lifecycle test drives a real tmux server and points agentctl at its
fake with ``AGENTCTL_CLAUDE_BIN``, while a clean environment has no
suite variables and interactive harness resolution ignores PATH and
the empty HOME in favour of fixed install locations, so running it
here would launch whatever real harness the host has installed. The
eval refuses to do that rather than calling it a fake.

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
        [--root DIR] [--strict-core]

A default temp root is removed on success and kept, with its path
printed, on failure; ``--root`` always keeps the tree it names.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import shutil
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
    "cannot run tmux",
    "herdr executable not found",
    "needs a wrkslots executable",
    "no herdr workspace",
    "systemctl --user disable",
)
REGISTRIES = ("work/.agentctl", "default-registry", "refusal-registry")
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


def missing_tool_ambience(records: Sequence[CommandRecord]) -> list[str]:
    """One line per absent-tool leak into an ordinary command.

    Repeats collapse by command and phrase, since ``status`` polled in
    a wait isn't twenty findings. A warning on stderr and a JSON field
    reporting the same absence both count, because section 8.3 doesn't
    give machine-readable output a pass.
    """
    seen: dict[tuple[str, str], str] = {}
    for record in records:
        if not record.ordinary:
            continue
        for line in (record.stderr + "\n" + record.stdout).splitlines():
            lowered = line.lower()
            for phrase in AMBIENCE:
                if phrase in lowered:
                    seen.setdefault((record.label.split()[0], phrase),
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


@dataclass
class CoreEval:
    source_binary: Path
    root: Path
    records: list[CommandRecord] = field(default_factory=list)
    findings: list[str] = field(default_factory=list)
    not_covered: list[str] = field(default_factory=list)

    @property
    def binary(self) -> Path:
        return self.root / "dist/agentctl"

    @property
    def work(self) -> Path:
        return self.root / "work"

    @property
    def registry(self) -> Path:
        return self.work / ".agentctl"

    def finding(self, name: str, detail: str) -> None:
        self.findings.append(name)
        print(f"FINDING {name}: {detail}")

    def uncovered(self, name: str, detail: str) -> None:
        self.not_covered.append(name)
        print(f"NOT-COVERED {name}: {detail}")

    def run(self, phase: str, step: str, *args: str,
            registry: Path | None = None, bare: bool = False,
            ordinary: bool = True,
            expect: int | None = 0) -> subprocess.CompletedProcess[str]:
        argv = [str(self.binary)]
        if not bare:
            argv += ["--registry", str(registry or self.registry)]
        argv += list(args)
        try:
            proc = subprocess.run(
                argv, cwd=self.work, env=clean_environment(self.root),
                capture_output=True, text=True, check=False,
                timeout=COMMAND_TIMEOUT_SECONDS)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise EvalFailure(phase, step,
                              f"{shlex.join(argv)} didn't run: {exc}") from exc
        self.records.append(CommandRecord(
            label=" ".join(args[:2]), returncode=proc.returncode,
            stdout=proc.stdout, stderr=proc.stderr, ordinary=ordinary))
        if expect is not None and proc.returncode != expect:
            raise EvalFailure(
                phase, step,
                f"{shlex.join(argv)} exited {proc.returncode}, expected "
                f"{expect}\nstdout: {proc.stdout}\nstderr: {proc.stderr}")
        return proc

    def json_run(self, phase: str, step: str, *args: str,
                 registry: Path | None = None, ordinary: bool = True,
                 expect: int | None = 0) -> object:
        proc = self.run(phase, step, *args, registry=registry,
                        ordinary=ordinary, expect=expect)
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
        fake.write_text(FAKE_CLAUDE.replace("__ROOT__", repr(str(self.root))),
                        encoding="utf-8")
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
            require(self.names(phase, "list", registry) == ["worker"],
                    phase, "list", "the default start registered nothing")
            self.run(phase, "stop", "stop", "worker", registry=registry)
            print(f"{phase}: PASS — start --mode headless works without "
                  "--detached or a systemd user manager.")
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
        if status.get("pinned") is not True and record.get("pinned") is not True:
            self.finding(
                "headless-pinned-dropped",
                "start --pinned exited 0, but neither status nor the "
                "record carries pinned, so a headless lane can't be "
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
        if retained:
            doctor = self.run(phase, "doctor", "doctor", registry=registry,
                              ordinary=False, expect=None)
            self.finding(
                "missing-backend-retains-record",
                "the Herdr and tmux refusals came after the record was "
                f"written, so {retained} stay registered as "
                "launch_failed and list then exits 1 on their probe "
                f"errors. Doctor over that registry exits "
                f"{doctor.returncode}: {doctor.stderr.strip()} A core "
                "user who tries an interactive start once has poisoned "
                "list and doctor until they find the dead-record "
                "retirement command.")
        print(f"{phase}: PASS — every absent optional feature refused "
              "by name: " + "; ".join(said) + ".")

    def uncovered_parts(self) -> None:
        self.uncovered(
            "interactive-fake-harness",
            "no PATH seam exists. rs/agentctl/tests/tmux_lifecycle.rs "
            "drives a real tmux server against fixtures/fake_claude.txt "
            "and points agentctl at it with AGENTCTL_CLAUDE_BIN, which a "
            "clean environment doesn't carry; resolve_harness_executable "
            "in rs/agentctl/src/client.rs otherwise ignores PATH and "
            "$HOME and searches fixed install locations, the account "
            "home from getpwuid included. With a real tmux this eval "
            "would launch whatever harness the host has installed, so "
            "it won't. The product seam the spec needs is a harness "
            "executable an ordinary profile or PATH can name.")
        self.uncovered(
            "fake-terminal-backend",
            "the suite ships fake Herdr scripts for narrow read paths "
            "(herdr_subagents_tui_read.rs and friends) and no stateful "
            "fake backend a start/send/read/stop walk can use. The "
            "tmux lifecycle test that covers that walk is #[ignore]d "
            "as load-sensitive and uses the real tmux, so interactive "
            "core currently has no eval that runs in validation.")
        self.uncovered(
            "old-record-fixtures",
            "rs/agentctl/testdata and tests/fixtures hold no record "
            "from any released version -- no pre-assignment record, "
            "no archived generation, no retained queue history -- and "
            "status carries no assignment field that could read "
            "unknown. Hand-writing a record from today's shape and "
            "deleting fields would test this eval's guess about old "
            "versions, so the gap stays named: capture real records "
            "per release, then read them here.")
        self.uncovered(
            "enabling-reporting-in-place",
            "assignment is an unrecognized subcommand and capabilities "
            "names no assignments, so the second half of section "
            "8.3's core eval -- everything core created arriving "
            "unknown, the archived lane not becoming finished -- has "
            "nothing to enable yet.")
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

    def final_tree(self) -> None:
        phase = "filesystem diff and processes"
        entries = tree_entries(self.root)
        problems = core_tree_problems(entries)
        require(not problems, phase, "tree", "; ".join(problems))
        leftovers = leftover_processes(self.root)
        require(not leftovers, phase, "processes", "; ".join(leftovers))
        ambience = missing_tool_ambience(self.records)
        if ambience:
            self.finding(
                "missing-tools-warn",
                "section 8.3 says a missing tool isn't worth a line "
                "from an ordinary command, and these lines came "
                "anyway: " + " | ".join(ambience))
        else:
            print("missing tools: PASS — no ordinary command mentioned "
                  "an absent tool.")
        registries = [name for name in entries
                      if any(name.startswith(r + "/") for r in REGISTRIES)]
        print(f"{phase}: PASS — {len(registries)} registry entries, the "
              "fakes' own files and an empty HOME/XDG/tmp tree apart "
              "from the fake transcript; no journal, assignments, "
              "tracker cache, unit, timer, socket or process left "
              "running.")

    def cleanup(self) -> None:
        """Best effort stop, so a failure doesn't leak a wrapper."""
        if (self.root / "fakes").is_dir():
            (self.root / "fakes/release").touch()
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
        except EvalFailure:
            self.cleanup()
            raise
        self.uncovered_parts()
        self.final_tree()
        print(f"core map: {len(self.findings)} finding(s) "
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
    args = parser.parse_args(argv)
    source = args.agentctl.expanduser().resolve()
    if not source.is_file():
        print(f"FAIL setup step agentctl-binary: {source} isn't a file",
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
    evaluation = CoreEval(source_binary=source, root=root)
    try:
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
