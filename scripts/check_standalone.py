#!/usr/bin/env python3
"""Prove that one subset of the suite works with nothing else from the suite installed.

The package checks prove that each distribution installs alone and answers ``--help``. This check
asks the next question a user asks: with only this subset installed, does its quickstart workflow
actually run? Each subset's projects are built as wheels from a copy of their source and installed
into a fresh virtual environment that cannot see the interpreter's own site-packages, with only
their declared third-party dependencies copied in beside them. Commands then run with an empty
environment: a fresh ``HOME``, and a ``PATH`` holding that environment's ``bin`` plus every
ordinary system command except those the suite (or Herdr) installs and those the subset promises
not to need, wherever the validating host happens to have them. The check first proves that no
other suite command resolves, that no sibling package imports, and that every forbidden system
command is absent, then runs the subset's scenario.

A subset that quietly needs another suite tool's binary, configuration, or Herdr fails here
instead of on a stranger's machine. ``ai_docs/transient/2026-10-24-suite-a-la-carte.md`` explains
the subsets and the ones still to add.

    python3 scripts/check_standalone.py --list
    scripts/with-private-tmp --host-temp python3 scripts/check_standalone.py --subset wrkslots
    python3 scripts/check_standalone.py --subset wrkslots --json

The text keeps the shape callers read. ``--json`` prints one
``standalone-check/v1`` document instead -- the subsets for ``--list``, and
for a check every result beside the subsets that didn't run because one
before them stopped the line, taken when the run ends -- while a refusal
answers one ``standalone-check-error/v1`` document carrying the same words
stderr got. A line that contradicts itself does no work: ``--list
--subset wrkslots --keep`` used to list and stay quiet about the check
somebody thought they'd asked for, and ``--root`` on its own ran every
subset. The namespace runner keeps its exact protocol line and takes
nothing beside ``--root``, because its stdout is the parent's diagnostic
capture rather than a report.

Exit 0 means every named subset worked alone, or the list printed; exit
1 means a subset failed; exit 75 means only that a generous backstop ran
out, so there's no verdict to believe either way; exit 2 is a bad
command line or output that can't be written. An interrupt exits 130
and stops the command or runner it reached, unless a failure or a
backstop had already earned the verdict. Sandbox cleanup stays best
effort in a `finally`, since a scenario can leave a busy tree behind,
but a sandbox that couldn't be removed is named now rather than quietly
left for somebody else to find.

The wrkslots scenario runs in a PID namespace (#2811) and its config discovery walks up from
the sandbox, where an automounted home parent can refuse the lookup inside a user namespace;
the host-temp wrapper above is the gate's form (#2383).
"""

from __future__ import annotations

import argparse
import importlib.metadata
import importlib.util
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import venv
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn, TextIO

REPO_ROOT = Path(__file__).resolve().parent.parent
PY_ROOT = REPO_ROOT / "py"

#: Directories searched for ordinary system commands, in PATH order.
SYSTEM_DIRECTORIES = ("/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin")

#: Commands the suite needs but does not install. Herdr is the suite's terminal server; a subset
#: that needs it has to say so by listing it in its own commands.
EXTERNAL_SUITE_COMMANDS = frozenset({"herdr"})


class CheckError(RuntimeError):
    """One subset failed to work on its own.

    ``shown`` marks a message whose text has already been through
    ``_shown`` -- the namespace runner's verdict lines, which the
    parent captures whole. Showing such a message again would escape
    its own escapes, so the report and the document carry it as it
    arrived.
    """

    def __init__(self, message: str = "", *, shown: bool = False) -> None:
        super().__init__(message)
        self.shown = shown


class NoResultError(CheckError):
    """No verdict: a generous backstop ran out before the checked condition held (#1765)."""


# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")
#: A usage refusal is bounded, so one very long word can't size the
#: report. A check's own failure isn't: it carries the failed
#: command's output, which is the diagnostic the gate log exists for.
_MAX_USAGE = 2000


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as its literal ``\\udcXX`` spelling.

    Arguments and paths that aren't UTF-8 arrive surrogateescaped, which
    no strict JSON caller can read back. Literal text that already
    spells one of this helper's escapes gets its backslash escaped in
    turn, so a raw byte and the six characters naming it never publish
    as one word.
    """
    if not any(0xD800 <= ord(c) <= 0xDFFF for c in text) \
            and not _ESCAPE_SHAPED.search(text):
        return text
    shown: list[str] = []
    for index, char in enumerate(text):
        if 0xD800 <= ord(char) <= 0xDFFF:
            shown.append(f"\\u{ord(char):04x}")
        elif char == "\\" and _ESCAPE_SHAPED.match(text, index):
            shown.append("\\u005c")
        else:
            shown.append(char)
    return "".join(shown)


def _error_text(exc: BaseException) -> str:
    """An error's words, shown once however they arrived."""
    if isinstance(exc, CheckError) and exc.shown:
        return str(exc)
    return _shown(str(exc))


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace keeps a word that isn't UTF-8 in the
    literal spelling _shown puts in the document.
    """
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an exit
    the check already earned, in either direction.

    The stream first, since library callers capture it there, and the
    descriptor behind a stream that's closed or missing.
    """
    stream = sys.stderr
    if stream is not None:
        try:
            stream.write(text)
            stream.flush()
            return
        except (OSError, ValueError):
            pass
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    detail = (f"[Errno {failure.errno}] {failure.strerror}"
              if failure.errno is not None and failure.strerror
              else failure.strerror or str(failure))
    _stderr(f"check_standalone: cannot write {what} to stdout: {detail}\n")
    return False


def _jsonable(value: object) -> object:
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, dict):
        return {key: _jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    return value


def _emit(document: dict[str, object], what: str, *, shown: bool = False) -> bool:
    # ``shown`` is for the parser, which bounded the text it had already
    # put through _shown, and for the check document, whose strings
    # _result_document and main show field by field because a runner
    # diagnostic arrives already shown. Showing either twice would
    # escape its own escapes.
    ready = document if shown else _jsonable(document)
    return _stdout(json.dumps(ready, sort_keys=True, allow_nan=False) + "\n", what)


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape. A line the
    parser finished keeps an abbreviation instead: main passes what
    argparse actually parsed for the contradictions it judges itself.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str, as_json: bool | None = None) -> NoReturn:
        shown = _shown(message)
        if len(shown) > _MAX_USAGE:
            shown = shown[:_MAX_USAGE - 3] + "..."
        if _json_in_argv(self.words) if as_json is None else as_json:
            _emit({"schema": "standalone-check-error/v1", "message": shown,
                   "exit_code": 2}, "the error document", shown=True)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {shown}\n")
        raise SystemExit(2)


class _Once(argparse.Action):
    """A scalar option somebody may name once.

    Argparse would otherwise let the last ``--root`` win in silence,
    which is how the runner ends up in a sandbox nobody chose.
    """

    def __call__(
        self,
        parser: argparse.ArgumentParser,
        namespace: argparse.Namespace,
        values: object,
        option_string: str | None = None,
    ) -> None:
        if getattr(namespace, self.dest, None) is not None:
            parser.error(f"{self.option_strings[0]} may be named once; "
                         "a line that contradicts itself does no work")
        setattr(namespace, self.dest, values)


def suite_commands() -> frozenset[str]:
    """Every command name the suite installs, read from the tree so a new tool is covered."""

    names = {entry.name for entry in (PY_ROOT / "bin").iterdir()}
    manifests = sorted((REPO_ROOT / "rs").glob("*/Cargo.toml"))
    manifests.append(REPO_ROOT / "vibe-talk" / "Cargo.toml")
    for manifest in manifests:
        section = ""
        try:
            text = manifest.read_text(encoding="utf-8")
        except (OSError, UnicodeError) as exc:
            # The inventory is what proves no other suite command is
            # visible, so a manifest nobody can read fails the check
            # by name rather than shrinking the inventory.
            raise CheckError(f"cannot read the suite inventory at {manifest}: {exc}") from exc
        for line in text.splitlines():
            stripped = line.strip()
            if stripped.startswith("["):
                section = stripped
                continue
            match = re.fullmatch(r'name\s*=\s*"([^"]+)"', stripped)
            if section == "[[bin]]" and match:
                names.add(match.group(1))
    return frozenset(names | EXTERNAL_SUITE_COMMANDS)


def suite_packages() -> tuple[str, ...]:
    """Import names of every Python distribution in the suite: each py/ directory with a project."""

    return tuple(
        sorted(
            manifest.parent.name
            for manifest in PY_ROOT.glob("*/pyproject.toml")
            if (manifest.parent / "__init__.py").is_file()
        )
    )


#: How long a killed child's pipes get to close on their own before
#: the check closes its own ends. A descendant that started its own
#: session can hold those pipes long after the child is dead, and the
#: output is being discarded either way, so this only has to cover an
#: ordinary death on a hot machine.
_REAP_PIPE_SECONDS = 2.0
#: The bound on reaping a killed child itself. SIGKILL can't be
#: refused, so running this out means the kernel hasn't finished with
#: the process; the check gives up rather than hanging on a backstop
#: whose whole promise is that it returns.
_CHILD_REAP_SECONDS = 60.0


def _kill_group(pid: int) -> None:
    """Kill a child's group, if it's still there to kill."""
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def _stop_child(process: subprocess.Popen[str]) -> KeyboardInterrupt | None:
    """Kill a child's group and reap the child inside a bound.

    The pipes get a brief chance to close on their own, which is the
    ordinary death. If they don't -- a descendant in a session of its
    own is holding them -- the check closes its own ends and waits on
    the process itself, so it never waits for a process it didn't
    start. An interrupt that arrives during the reap doesn't abandon
    it; the caller decides what it means beside the original ending.
    """
    interrupt: KeyboardInterrupt | None = None
    try:
        _kill_group(process.pid)
    except KeyboardInterrupt as exc:
        interrupt = exc
    try:
        process.communicate(timeout=_REAP_PIPE_SECONDS)
        return interrupt
    except KeyboardInterrupt as exc:
        if interrupt is None:
            interrupt = exc
    except (subprocess.TimeoutExpired, OSError, ValueError):
        pass
    for stream in (process.stdout, process.stderr):
        if stream is not None:
            try:
                stream.close()
            except (OSError, ValueError):
                pass
    deadline = time.monotonic() + _CHILD_REAP_SECONDS
    while True:
        try:
            process.wait(timeout=max(0.0, deadline - time.monotonic()))
            break
        except subprocess.TimeoutExpired:
            break
        except KeyboardInterrupt as exc:
            if interrupt is None:
                interrupt = exc
            if time.monotonic() >= deadline:
                break
    return interrupt


def _communicate(process: subprocess.Popen[str], timeout: float) -> tuple[str, str]:
    """A child's output, with no ending that leaves the child running.

    Each of these children leads its own session, so a terminal
    interrupt reaches this process alone. Whatever ends the wait -- a
    timeout, an interrupt, or anything else -- the child's group is
    killed and the child reaped inside a bound before the ending
    moves on. An interrupt met during that reap becomes the ending,
    unless the wait was interrupted already.
    """
    try:
        return process.communicate(timeout=timeout)
    except BaseException as exc:
        interrupt = _stop_child(process)
        if interrupt is not None and not isinstance(exc, KeyboardInterrupt):
            raise interrupt from exc
        raise


@dataclass
class Sandbox:
    """One subset's private installation and the environment its commands run in."""

    root: Path
    #: The virtual environment's site-packages, where the subset is installed.
    site: Path
    env: dict[str, str]

    @property
    def work(self) -> Path:
        return self.root / "work"

    def run(
        self,
        argv: list[str],
        *,
        cwd: Path | None = None,
        expect: int = 0,
        timeout: int = 300,
        extra_env: Mapping[str, str] | None = None,
    ) -> str:
        """Run one command in the sandbox and return its stdout; any other exit status fails.

        Each command leads its own process group, so a timeout kills everything it started.
        """

        env = dict(self.env)
        if extra_env:
            env.update(extra_env)
        directory = cwd or self.work
        if not directory.is_dir():
            raise CheckError(
                f"{argv[0]}: working directory {directory} is not a directory")
        try:
            process = subprocess.Popen(
                argv,
                cwd=directory,
                env=env,
                text=True,
                errors="replace",
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                start_new_session=True,
            )
        except FileNotFoundError as exc:
            raise CheckError(f"{argv[0]}: not installed in this subset's environment") from exc
        except OSError as exc:
            raise CheckError(f"{argv[0]}: cannot start: {exc}") from exc
        try:
            stdout, stderr = _communicate(process, timeout)
        except subprocess.TimeoutExpired as exc:
            raise CheckError(f"timed out after {timeout}s: {' '.join(argv)}") from exc
        if process.returncode != expect or "Traceback (most recent call last)" in stdout + stderr:
            raise CheckError(
                f"{' '.join(argv)}: exit {process.returncode}, expected {expect}\n"
                f"stdout:\n{stdout}\nstderr:\n{stderr}"
            )
        return stdout


@dataclass(frozen=True)
class Subset:
    """What a user installs for one standalone use, and the workflow that proves it works."""

    name: str
    summary: str
    #: Source directories under py/ installed into the subset's private environment.
    projects: tuple[str, ...]
    #: Third-party distributions the projects declare, copied from the validating interpreter.
    dependencies: tuple[str, ...]
    #: Commands the subset itself provides; every other suite command must be absent.
    commands: tuple[str, ...]
    scenario: Callable[[Sandbox], None]
    #: Ordinary system commands the subset claims not to need; they are withheld from its PATH.
    withheld: tuple[str, ...] = ()
    #: Run the scenario in a PID namespace of its own, so a scenario step
    #: that censuses processes (wrkslots remove) sees only the scenario's
    #: processes and its cost stops scaling with the host's process
    #: count (#2811).  Hosts without unprivileged namespaces fail naming
    #: the probe reason, unless WRKSLOTS_TEST_ALLOW_HOST_CENSUS=1 opts
    #: into the host-wide census.
    pid_namespace_scenario: bool = False


#: Generous backstop for the standalone removal condition wait (#1765):
#: about 15x the worst loaded observation (113 s); it bounds a hang, never
#: decides the verdict, and running out reports no result (exit 75).
_REMOVE_BACKSTOP_SECONDS = 1800
_REMOVE_POLL_SECONDS = 2.0
#: The namespace runner gets the removal backstop plus room for the
#: rest of the scenario; running it out is no result, like the
#: condition wait inside it.
_RUNNER_BACKSTOP_SECONDS = _REMOVE_BACKSTOP_SECONDS + 300


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise CheckError(message)


# ---- scenarios ------------------------------------------------------------------------------------

_AGENT_SCRIPT = """\
set -eu
wrkslots create s1 --slot-type agent --coordinator-authorized --agent worker-a --task t1 \\
  --purpose 'standalone check' --coordinator-pid "$COORDINATOR_PID" --owner-pid $$ \\
  --repo product=product --branch product=worker-a/t1 --representation worktree
git -C worktrees/slots/s1/product commit -q --allow-empty -m 'standalone work'
printf 'Work committed on worker-a/t1.\\n' > "$HANDOFF"
wrkslots write-handoff s1 --agent worker-a --owner-pid $$ --expected-generation 1 \\
  --from-file "$HANDOFF"
wrkslots release s1 --agent worker-a --owner-pid $$ --expected-generation 1
"""


def wrkslots_scenario(box: Sandbox) -> None:
    """A whole slot lifecycle with the shipped example liveness probe and no session manager.

    The check is the coordinator. Its child shell plays the agent: it creates its own slot (as an
    assigned agent may), commits, writes a handoff, and releases. The coordinator then reads the
    handoff and removes the slot once the project's liveness record says the agent is dead.
    """

    project = box.work / "project"
    remote = box.work / "remote.git"
    product = project / "product"
    product.mkdir(parents=True)
    box.run(["git", "init", "-q", "--bare", str(remote)])
    box.run(["git", "init", "-q", "-b", "main"], cwd=product)
    box.run(["git", "commit", "-q", "--allow-empty", "-m", "init"], cwd=product)
    box.run(["git", "remote", "add", "origin", str(remote)], cwd=product)
    box.run(["git", "push", "-q", "origin", "main"], cwd=product)
    box.run(["git", "fetch", "-q", "origin"], cwd=product)

    # The generic example probe answers from a file per agent; it knows nothing of agentctl.
    probe = box.site / "wrkslots" / "examples" / "liveness_probe.py"
    tools = project / "tools"
    tools.mkdir()
    shutil.copy2(probe, tools / "liveness_probe.py")
    (tools / "liveness_probe.py").chmod(0o755)
    box.run(
        ["wrkslots", "init", ".", "--worktrees-dir", "worktrees/slots",
         "--liveness-command", "tools/liveness_probe.py"],
        cwd=project,
    )
    coordinator = {"COORDINATOR_PID": str(os.getpid()), "HANDOFF": str(box.work / "handoff.md")}
    box.run(["sh", "-c", _AGENT_SCRIPT], cwd=project, extra_env=coordinator)

    liveness = project / ".agent-liveness"
    liveness.mkdir()
    (liveness / "worker-a").write_text("dead\n", encoding="utf-8")
    pid = str(os.getpid())
    handoff = box.run(["wrkslots", "read-handoff", "s1", "--coordinator-pid", pid], cwd=project)
    _require("Work committed on worker-a/t1." in handoff, f"handoff not returned:\n{handoff}")
    # The scenario proves the standalone lifecycle, not lock-budget
    # enforcement: its removal must not race the product's 60-second
    # remove budget under host load (#1748, #1765). The default stays.
    # The verdict waits on the completion condition (no active slot and
    # no slot directory) behind a generous backstop; only the backstop
    # running out ends the wait, and that reports no result, not a
    # failure (owner rule 346: condition-based waits only).
    backstop = time.monotonic() + _REMOVE_BACKSTOP_SECONDS
    try:
        box.run(
            ["wrkslots", "remove", "s1", "--coordinator-pid", pid, "--expected-generation", "1",
             "--no-lock-budget"],
            cwd=project,
            timeout=_REMOVE_BACKSTOP_SECONDS,
        )
    except CheckError as exc:
        if "timed out after" in str(exc):
            raise NoResultError(
                f"standalone wrkslots removal produced no result within the "
                f"{_REMOVE_BACKSTOP_SECONDS}s backstop (#1765)"
            ) from exc
        raise
    status = ""
    while True:
        status = box.run(["wrkslots", "status"], cwd=project)
        if " active=0 " in status and not (project / "worktrees" / "slots" / "s1").exists():
            break
        if time.monotonic() >= backstop:
            raise NoResultError(
                f"standalone wrkslots removal produced no result: the slot was still "
                f"present after the {_REMOVE_BACKSTOP_SECONDS}s backstop (#1765):\n{status}"
            )
        time.sleep(_REMOVE_POLL_SECONDS)
    _require(" active=0 " in status, f"slot still active after remove:\n{status}")
    _require(not (project / "worktrees" / "slots" / "s1").exists(), "slot directory remains")
    subject = box.run(["git", "log", "-1", "--format=%s", "worker-a/t1"], cwd=product)
    _require(subject.strip() == "standalone work", f"agent branch lost its work: {subject!r}")


SUBSETS: tuple[Subset, ...] = (
    Subset(
        name="wrkslots",
        summary="worktree slots for any agents, with no agentctl, Herdr, systemd, or sudo",
        projects=("wrkslots",),
        dependencies=(),
        commands=("wrkslots",),
        scenario=wrkslots_scenario,
        withheld=(
            "sudo", "systemd-run", "systemctl", "busctl", "fuse2fs", "mkfs.ext4", "mount",
            "umount",
        ),
        pid_namespace_scenario=True,
    ),
)


# ---- installation -------------------------------------------------------------------------------


def _run_host(argv: list[str], what: str) -> None:
    """Run one installation step with the validating interpreter's environment."""

    try:
        proc = subprocess.run(
            argv,
            env={**os.environ, "PIP_DISABLE_PIP_VERSION_CHECK": "1", "PIP_NO_INPUT": "1"},
            text=True,
            errors="replace",
            capture_output=True,
            check=False,
            timeout=300,
        )
    except subprocess.TimeoutExpired as exc:
        raise CheckError(f"{what} timed out after 300s") from exc
    except OSError as exc:
        raise CheckError(f"{what} cannot start: {exc}") from exc
    if proc.returncode != 0:
        raise CheckError(f"{what} failed:\n{proc.stdout}{proc.stderr}")


def _install_projects(subset: Subset, root: Path, python: Path) -> None:
    """Build each project as a wheel from a private copy, then install it into the environment.

    Building from a copy keeps build output out of the source tree. The wheel is installed with
    the environment's own interpreter as the target, so its console scripts start that
    interpreter and nothing else.
    """

    if importlib.util.find_spec("setuptools") is None:
        raise CheckError(
            "the validating interpreter needs setuptools (the projects' build backend), because "
            "this check builds offline"
        )
    wheels = root / "wheels"
    for directory in subset.projects:
        copy = root / "src" / directory
        shutil.copytree(
            PY_ROOT / directory,
            copy,
            ignore=shutil.ignore_patterns("__pycache__", "build", "*.egg-info", "tests"),
        )
        _run_host(
            [sys.executable, "-m", "pip", "wheel", "--quiet", "--no-deps", "--no-index",
             "--no-build-isolation", "--wheel-dir", str(wheels), str(copy)],
            f"building {directory}",
        )
    for wheel in sorted(wheels.glob("*.whl")):
        _run_host(
            [sys.executable, "-m", "pip", "--python", str(python), "install", "--quiet",
             "--no-deps", "--no-index", str(wheel)],
            f"installing {wheel.name}",
        )


def _copy_dependencies(subset: Subset, site: Path) -> None:
    """Copy each declared third-party distribution's installed files, and nothing else."""

    for name in subset.dependencies:
        try:
            distribution = importlib.metadata.distribution(name)
        except importlib.metadata.PackageNotFoundError as exc:
            raise CheckError(f"{subset.name} needs {name}, which this interpreter lacks") from exc
        base = Path(str(distribution.locate_file("")))
        copied = 0
        for relative in distribution.files or ():
            if relative.parts and relative.parts[0] == "..":
                continue
            source = base / relative
            if source.is_file():
                destination = site / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, destination)
                copied += 1
        _require(copied > 0, f"{name}: its installed file list names no files to copy")


def _system_tools(root: Path, excluded: frozenset[str]) -> Path:
    """Link every ordinary system command except the excluded ones into one PATH directory.

    Git is pinned to /usr/bin/git when it exists: a host git wrapper may
    detach telemetry after its foreground Git exits, and such a child
    correctly counts as live checkout use, which would make the wrkslots
    scenario race its own instrumentation under the real census.
    """

    farm = root / "system-bin"
    farm.mkdir()
    system_git = Path("/usr/bin/git")
    if system_git.is_file() and "git" not in excluded:
        os.symlink(system_git, farm / "git")
    for directory in SYSTEM_DIRECTORIES:
        try:
            with os.scandir(directory) as iterator:
                entries = sorted(iterator, key=lambda entry: entry.name)
        except OSError:
            continue
        for entry in entries:
            name = entry.name
            if name in excluded or os.path.lexists(farm / name):
                continue
            if os.access(entry.path, os.X_OK) and not entry.is_dir():
                os.symlink(entry.path, farm / name)
    return farm


def _sandbox_env(root: Path) -> dict[str, str]:
    """The environment a subset's commands run in, rebuilt from its root."""

    home = root / "home"
    return {
        "HOME": str(home),
        "PATH": f"{root / 'venv' / 'bin'}:{root / 'system-bin'}",
        "PYTHONNOUSERSITE": "1",
        "PYTHONDONTWRITEBYTECODE": "1",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TMPDIR": str(root / "tmp"),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "NO_COLOR": "1",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "standalone",
        "GIT_AUTHOR_EMAIL": "standalone@example.invalid",
        "GIT_COMMITTER_NAME": "standalone",
        "GIT_COMMITTER_EMAIL": "standalone@example.invalid",
        # A fixed machine shard keeps the host's name out of wrkslots state and output.
        "WRKSLOTS_MACHINE": "standalone",
    }


def _namespace_probe(venv_python: Path) -> tuple[Path, Path] | str:
    """The unshare command and real interpreter, or why namespaces are unavailable.

    A returned reason is a genuine answer (no unshare, a denial, a
    missing interpreter) and stays the caller's named hard red; a
    probe that times out raises NoResultError instead, because it
    answered nothing.
    """

    unshare = shutil.which("unshare")
    if unshare is None:
        return "unshare is not on PATH"
    try:
        # A backstop only: a probe that cannot answer is no result,
        # never a verdict (owner rule 346).
        probe = subprocess.run(
            [unshare, "--user", "--map-root-user", "--pid", "--fork", "--kill-child",
             "--mount-proc", "true"],
            text=True,
            errors="replace",
            capture_output=True,
            check=False,
            timeout=60,
        )
    except subprocess.TimeoutExpired as exc:
        raise NoResultError(
            "unshare probe produced no result within the 60s backstop (#2811)"
        ) from exc
    except OSError as exc:
        return f"unshare probe could not start: {exc}"
    if probe.returncode != 0:
        return f"unshare probe exited {probe.returncode}: {probe.stderr.strip()}"
    real_python = Path(os.path.realpath(venv_python))
    if not real_python.is_file():
        return f"resolved interpreter {real_python} is not a file"
    return Path(unshare), real_python


def _run_scenario(box: Sandbox, subset: Subset) -> None:
    """Run one subset's scenario, in a PID namespace when the subset asks for one."""

    if not subset.pid_namespace_scenario:
        subset.scenario(box)
        return
    venv_python = box.root / "venv" / "bin" / "python"
    probe = _namespace_probe(venv_python)
    if isinstance(probe, str):
        if os.environ.get("WRKSLOTS_TEST_ALLOW_HOST_CENSUS") != "1":
            raise CheckError(
                f"PID namespace unavailable ({probe}); the {subset.name} "
                "scenario would run its process census host-wide (#2811); "
                "set WRKSLOTS_TEST_ALLOW_HOST_CENSUS=1 on a host known to "
                "lack namespaces"
            )
        _stderr(
            f"check_standalone: PID namespace unavailable ({_shown(probe)}); running "
            f"the {_shown(subset.name)} scenario host-wide under "
            "WRKSLOTS_TEST_ALLOW_HOST_CENSUS=1, so its process census "
            "scales with the host\n"
        )
        subset.scenario(box)
        return
    unshare, real_python = probe
    argv = [
        str(unshare),
        "--user",
        "--map-root-user",
        "--pid",
        "--fork",
        "--kill-child",
        "--mount-proc",
        str(real_python),
        str(REPO_ROOT / "scripts" / "pid_namespace_init.py"),
        "--",
        str(venv_python),
        "-I",
        str(REPO_ROOT / "scripts" / "check_standalone.py"),
        "--run-scenario",
        subset.name,
        "--root",
        str(box.root),
    ]
    try:
        process = subprocess.Popen(
            argv,
            text=True,
            errors="replace",
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
    except OSError as exc:
        raise CheckError(f"namespace scenario runner could not start: {exc}") from exc
    try:
        stdout, stderr = _communicate(process, _RUNNER_BACKSTOP_SECONDS)
    except subprocess.TimeoutExpired as exc:
        raise NoResultError(
            f"{subset.name} scenario produced no result within the "
            f"{_RUNNER_BACKSTOP_SECONDS}s runner backstop"
        ) from exc
    if process.returncode in (130, -signal.SIGINT):
        # The runner took the interrupt. 130 is the runner answering
        # it; -2 is the namespace machinery dying by SIGINT before
        # the runner could answer, which is the same event wearing a
        # different number. Neither is a verdict on the subset.
        raise KeyboardInterrupt(
            f"the {subset.name} scenario runner was interrupted "
            f"(exit {process.returncode})")
    if process.returncode == 75:
        # The runner showed its verdict lines before printing them,
        # and captured text can't carry a surrogate, so the whole
        # diagnostic arrives already shown.
        raise NoResultError(stdout + stderr, shown=True)
    if process.returncode != 0:
        raise CheckError(
            f"{_shown(subset.name)} scenario in its PID namespace: exit "
            f"{process.returncode}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            shown=True,
        )
    if stderr.strip():
        # Surface namespace-init warnings (slow cleanup) in the step log.
        _stderr(f"check_standalone: {_shown(subset.name)} namespace stderr:\n"
                f"{_shown(stderr)}\n")


def _site_packages(python: str) -> Path:
    """The site-packages an interpreter reports, or a named failure.

    This is a probe, like the namespace one beside it: an answer that
    says no is a failure, while a probe that can't answer inside its
    backstop is no result. The installation and scenario commands
    keep the other reading, because a timeout there is work that
    didn't finish rather than a question nobody answered.
    """
    try:
        found = subprocess.run(
            [python, "-I", "-c",
             "import sysconfig; print(sysconfig.get_paths()['purelib'])"],
            text=True, errors="replace", capture_output=True, check=False, timeout=60,
        )
    except subprocess.TimeoutExpired as exc:
        raise NoResultError(
            f"{python} produced no result within the 60s backstop "
            "when asked for its site-packages") from exc
    except (OSError, subprocess.SubprocessError) as exc:
        raise CheckError(f"cannot ask {python} for its site-packages: {exc}") from exc
    reported = found.stdout.strip()
    if found.returncode != 0 or not reported or "\n" in reported:
        detail = found.stderr.strip() or reported or "it printed nothing"
        raise CheckError(
            f"{python} didn't report one site-packages directory "
            f"(exit {found.returncode}): {detail}")
    return Path(reported)


def _command_shebang(path: Path) -> str:
    """An installed command's first line, judged without blocking on it.

    An empty command, one that isn't UTF-8 and anything that isn't a
    regular file are failed installations, not tracebacks; the open
    doesn't block, so a FIFO in a command's place can't hang the check.
    """
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError as exc:
        raise CheckError(f"{path}: cannot read the installed command: {exc}") from exc
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise CheckError(f"{path}: the installed command is not a regular file")
        data = os.read(descriptor, 65536)
    except OSError as exc:
        raise CheckError(f"{path}: cannot read the installed command: {exc}") from exc
    finally:
        os.close(descriptor)
    if not data:
        raise CheckError(f"{path}: the installed command is empty, so it has no shebang")
    if len(data) == 65536 and b"\n" not in data:
        raise CheckError(f"{path}: the installed command's first line is too long to judge")
    try:
        return data.splitlines()[0].decode("utf-8")
    except UnicodeError as exc:
        raise CheckError(f"{path}: the installed command's shebang isn't UTF-8") from exc


def _scenario_main(subset_name: str, root: Path) -> int:
    """Run one subset's scenario inside its PID namespace (runner entry point)."""

    if os.getppid() != 1:
        # The namespace init is PID 1 and this runner is its primary
        # child; anything else means the scenario is not namespaced.
        _stderr(
            "check_standalone: FAIL: scenario runner is not in its PID "
            f"namespace (ppid={os.getppid()})\n"
        )
        return 1
    subset = next(item for item in SUBSETS if item.name == subset_name)
    try:
        # The interpreter probe is inside the boundary too: the parent
        # should meet a named failure, not a traceback about sysconfig.
        box = Sandbox(root, _site_packages(sys.executable), _sandbox_env(root))
        subset.scenario(box)
    except NoResultError as exc:
        _stderr(f"check_standalone: NO_RESULT: {_shown(subset.name)}: "
                f"{_error_text(exc)}\n")
        return 75
    except (CheckError, OSError, subprocess.SubprocessError, ValueError) as exc:
        _stderr(f"check_standalone: FAIL: {_shown(subset.name)}: {_error_text(exc)}\n")
        return 1
    except KeyboardInterrupt:
        _stderr(f"check_standalone: interrupted while running {_shown(subset.name)}\n")
        return 130
    return 0


def _sandbox(subset: Subset, root: Path) -> Sandbox:
    every_command = suite_commands()
    unknown = set(subset.commands) - every_command
    _require(not unknown, f"{subset.name}: commands not in the suite inventory: {sorted(unknown)}")

    environment = root / "venv"
    venv.EnvBuilder(with_pip=False, system_site_packages=False, symlinks=True).create(environment)
    python = environment / "bin" / "python"
    site = _site_packages(str(python))
    _install_projects(subset, root, python)
    _copy_dependencies(subset, site)
    withheld = frozenset(subset.withheld)
    farm = _system_tools(root, every_command | withheld)
    home = root / "home"
    for directory in (home, root / "tmp", root / "work"):
        directory.mkdir()
    env = _sandbox_env(root)
    box = Sandbox(root, site, env)

    path = env["PATH"]
    for command in sorted(every_command):
        found = shutil.which(command, path=path)
        if command in subset.commands:
            _require(
                found is not None and Path(found).parent == environment / "bin",
                f"{subset.name}: its own command {command} is not installed",
            )
        else:
            _require(found is None, f"{subset.name}: foreign suite command visible: {found}")
    for command in sorted(withheld):
        found = shutil.which(command, path=path)
        _require(found is None, f"{subset.name}: withheld system command visible: {found}")
    for command in subset.commands:
        shebang = _command_shebang(environment / "bin" / command)
        _require(
            shebang == f"#!{python}",
            f"{subset.name}: {command} starts {shebang!r}, not the environment's interpreter",
        )
    own = set(subset.projects)
    absent = [package for package in suite_packages() if package not in own]
    box.run(
        ["python3", "-c",
         "import importlib.util, sys; "
         "assert sys.prefix != sys.base_prefix, 'not the subset environment'; "
         "found = [n for n in sys.argv[1:] if importlib.util.find_spec(n) is not None]; "
         "sys.exit(f'sibling packages importable: {found}' if found else 0)",
         *absent]
    )
    return box


@dataclass
class _Outcome:
    """One subset's verdict, with the sandbox it left behind named."""

    subset: str
    status: str  # ok, fail, no_result or interrupted
    elapsed_s: float
    sandbox_root: Path | None
    kept: bool
    message: str | None
    cleanup_error: str | None
    error: BaseException | None = None
    #: The message came from the runner, already shown. Every other
    #: string in the outcome still needs _shown at the report.
    message_shown: bool = False


def _remove_sandbox(root: Path) -> None:
    """Remove the sandbox path itself, whatever a scenario left there.

    A sandbox that's already gone is the goal, not an error. A symlink
    or a plain file standing in its place is unlinked as itself, so
    cleanup never follows a link a scenario planted into a tree
    somebody else owns. Only a real directory meets rmtree.
    """
    try:
        info = root.lstat()
    except FileNotFoundError:
        return
    if not stat.S_ISDIR(info.st_mode):
        root.unlink()
        return
    try:
        shutil.rmtree(root)
    except FileNotFoundError:
        if os.path.lexists(root):
            raise


def _cleanup_sandbox(
    root: Path, keep: bool
) -> tuple[bool, str | None, KeyboardInterrupt | None]:
    """Keep or remove a sandbox, naming what couldn't be done.

    Cleanup is best effort, as it was before -- a scenario can leave a
    busy tree -- but a path that's still there is never left in
    silence. A path that's gone needs no explanation, however it went.
    """
    if keep:
        kept = os.path.lexists(root)
        if kept:
            _stderr(f"check_standalone: kept {_shown(str(root))}\n")
        return kept, None, None
    interrupt: KeyboardInterrupt | None = None
    try:
        _remove_sandbox(root)
        return False, None, None
    except KeyboardInterrupt as exc:
        interrupt, cleanup_error = exc, "cleanup was interrupted"
    except OSError as exc:
        cleanup_error = str(exc)
    if not os.path.lexists(root):
        return False, None, interrupt
    _stderr(f"check_standalone: could not remove {_shown(str(root))}: "
            f"{_shown(cleanup_error)}\n")
    return True, cleanup_error, interrupt


def _check_once(subset: Subset, keep: bool) -> _Outcome:
    """Install one subset and run it, reporting rather than raising.

    The caller needs the sandbox root and the elapsed time on the
    failure paths too, which an exception alone wouldn't carry.
    Cleanup sits in a ``finally``, so an exception nobody named -- the
    installation path calls plenty of library code whose families
    aren't worth betting a leaked sandbox on -- still removes the
    sandbox or names it under ``--keep``, then keeps propagating.
    Turning programming errors into a tidy verdict isn't this
    function's job, and the ``finally`` doesn't ask it to.
    """
    started = time.monotonic()
    root: Path | None = None
    status, message = "ok", None
    error: BaseException | None = None
    cleanup_error: str | None = None
    kept = False
    message_shown = False
    judged = False
    try:
        try:
            root = Path(tempfile.mkdtemp(prefix=f"standalone-{subset.name}-"))
            box = _sandbox(subset, root)
            for command in subset.commands:
                guide = box.run([command, "quickstart"])
                _require(bool(guide.strip()), f"{command} quickstart printed nothing")
            _run_scenario(box, subset)
        except KeyboardInterrupt as exc:
            status, message, error = "interrupted", "interrupted, so there's no verdict", exc
        except NoResultError as exc:
            status, message, error = "no_result", str(exc), exc
            message_shown = exc.shown
        except (CheckError, OSError, subprocess.SubprocessError, ValueError) as exc:
            status, message, error = "fail", str(exc) or type(exc).__name__, exc
            message_shown = isinstance(exc, CheckError) and exc.shown
        judged = True
    finally:
        if root is not None:
            kept, cleanup_error, cleanup_interrupt = _cleanup_sandbox(root, keep)
            if cleanup_interrupt is not None and judged and status == "ok":
                # Cleanup met the interrupt instead of the scenario,
                # and no failure or backstop had earned a verdict
                # yet. One that had keeps it: the interrupt then only
                # explains the sandbox that stayed behind.
                status = "interrupted"
                message = "interrupted, so there's no verdict"
                error, message_shown = cleanup_interrupt, False
    return _Outcome(subset.name, status, time.monotonic() - started, root,
                    kept, message, cleanup_error, error, message_shown)

def check(subset: Subset, keep: bool) -> float:
    """Install one subset, prove it is alone, run its quickstart and scenario."""
    outcome = _check_once(subset, keep)
    if outcome.error is not None:
        raise outcome.error
    return outcome.elapsed_s


def _subset_document(subset: Subset) -> dict[str, object]:
    return {
        "name": subset.name, "summary": subset.summary,
        "projects": list(subset.projects),
        "dependencies": list(subset.dependencies),
        "commands": list(subset.commands),
        "withheld": list(subset.withheld),
        "pid_namespace_scenario": subset.pid_namespace_scenario,
    }


def _result_document(outcome: _Outcome) -> dict[str, object]:
    # Shown field by field, because a runner diagnostic arrives
    # already shown while the root and a cleanup error don't. The
    # caller therefore emits the document as shown.
    return {
        "subset": _shown(outcome.subset), "status": outcome.status,
        "elapsed_s": round(outcome.elapsed_s, 3),
        "sandbox_root": (None if outcome.sandbox_root is None
                         else _shown(str(outcome.sandbox_root))),
        "kept": outcome.kept,
        "message": (outcome.message if outcome.message is None or outcome.message_shown
                    else _shown(outcome.message)),
        "cleanup_error": (None if outcome.cleanup_error is None
                          else _shown(outcome.cleanup_error)),
    }


def _judged_root(parser: _Parser, raw: str, as_json: bool) -> Path:
    """The runner's sandbox, judged before anything runs in it."""
    if raw == "":
        parser.error("--root must not be empty; an empty word isn't a sandbox",
                     as_json=as_json)
    path = Path(raw)
    try:
        info = path.stat()
    except OSError as exc:
        parser.error(f"--root {raw} cannot be judged: {exc.strerror or exc}; "
                     "a bad command line does no work", as_json=as_json)
    if not stat.S_ISDIR(info.st_mode):
        parser.error(f"--root {raw} is not a directory; a bad command line "
                     "does no work", as_json=as_json)
    return path


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog="check_standalone.py",
        description=(
            "Install one subset of the suite alone in a clean environment\n"
            "and run its quickstart workflow end to end, with no other\n"
            "suite command, sibling package or Herdr visible. With no\n"
            "--subset, every subset is checked, in table order, stopping\n"
            "at the first one that doesn't pass. A line that contradicts\n"
            "itself does no work."
        ),
        epilog=(
            "The text keeps the shape callers read. --json prints one\n"
            "standalone-check/v1 document -- the subsets for --list, and\n"
            "for a check every result beside the subsets that didn't run,\n"
            "taken when the run ends -- and a refusal answers one\n"
            "standalone-check-error/v1 document carrying the same words\n"
            "stderr got. Exit 0 means every named subset worked alone, or\n"
            "the list printed; exit 1 means a subset failed; exit 75 means\n"
            "only that a generous backstop ran out, so there's no verdict\n"
            "either way; exit 2 is a bad command line or output that can't\n"
            "be written. An interrupt stops the command or runner it\n"
            "reached and exits 130, unless a failure or a backstop had\n"
            "already earned the verdict, which cleanup then keeps.\n"
            "Sandbox cleanup stays best effort, but one that couldn't\n"
            "be removed is named.\n\n"
            "Examples:\n"
            "  check_standalone.py --list\n"
            "  check_standalone.py --subset wrkslots\n"
            "  check_standalone.py --subset wrkslots --json\n"
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.words = words
    parser.add_argument(
        "--subset",
        action="append",
        choices=[subset.name for subset in SUBSETS],
        help="subset to check; repeat for several, and naming one twice "
             "checks it once (default: all, in table order; checks only, "
             "not --list or the runner)",
    )
    parser.add_argument("--list", action="store_true",
                        help="list the subsets and exit; takes nothing beside --json")
    parser.add_argument(
        "--keep", action="store_true",
        help="keep each subset's temporary directory for inspection and name "
             "it (default: remove it, best effort; checks only)",
    )
    parser.add_argument(
        "--json", action="store_true",
        help="print one standalone-check/v1 document, and answer a refusal "
             "with one standalone-check-error/v1 document (checks and "
             "--list; the runner's stdout is its parent's diagnostics)",
    )
    parser.add_argument(
        "--run-scenario",
        action=_Once,
        choices=[subset.name for subset in SUBSETS],
        help="internal: run one subset's scenario in an existing sandbox, "
             "the namespace runner's own line; it takes only --root",
    )
    parser.add_argument("--root", action=_Once,
                        help="the runner's existing sandbox directory, for "
                             "--run-scenario only")
    arguments = parser.parse_args(words)
    as_json = bool(arguments.json)

    def refuse(message: str) -> NoReturn:
        parser.error(message, as_json=as_json)

    if arguments.run_scenario is not None:
        beside = [flag for flag, present in (
            ("--subset", bool(arguments.subset)), ("--list", arguments.list),
            ("--keep", arguments.keep), ("--json", as_json)) if present]
        if beside:
            refuse("--run-scenario is the namespace runner's own line and takes "
                   f"only --root, not {' or '.join(beside)}; a line that "
                   "contradicts itself does no work")
        if arguments.root is None:
            refuse("--run-scenario needs --root")
        return _scenario_main(arguments.run_scenario,
                              _judged_root(parser, arguments.root, as_json))
    if arguments.root is not None:
        refuse("--root only applies to --run-scenario; a line that contradicts "
               "itself does no work")
    if arguments.list:
        beside = [flag for flag, present in (
            ("--subset", bool(arguments.subset)), ("--keep", arguments.keep)) if present]
        if beside:
            refuse("--list lists the subsets and checks nothing (not "
                   f"{' or '.join(beside)}); a line that contradicts itself "
                   "does no work")
        if as_json:
            document = {"schema": "standalone-check/v1", "command": "list",
                        "ok": True, "exit_code": 0,
                        "subsets": [_subset_document(s) for s in SUBSETS]}
            return 0 if _emit(document, "the subset document") else 2
        text = "".join(f"{s.name}: {s.summary}\n" for s in SUBSETS)
        return 0 if _stdout(text, "the subset list") else 2

    chosen = [s for s in SUBSETS if not arguments.subset or s.name in arguments.subset]
    outcomes: list[_Outcome] = []
    exit_code = 0
    for subset in chosen:
        outcome = _check_once(subset, arguments.keep)
        outcomes.append(outcome)
        if outcome.status == "ok":
            if not as_json and not _stdout(
                    f"check_standalone: {_shown(subset.name)}: OK ({outcome.elapsed_s:.1f}s)\n",
                    "the check report"):
                # The caller isn't there; don't spend the next subset's
                # installation finding that out again.
                return 2
            continue
        exit_code = {"fail": 1, "no_result": 75, "interrupted": 130}[outcome.status]
        if outcome.status == "interrupted":
            _stderr(f"check_standalone: interrupted while checking "
                    f"{_shown(subset.name)}, so there's no verdict\n")
        else:
            label = "FAIL" if outcome.status == "fail" else "NO_RESULT"
            message_words = outcome.message or ""
            _stderr(f"check_standalone: {label}: {_shown(subset.name)}: "
                    f"{message_words if outcome.message_shown else _shown(message_words)}\n")
        break
    if as_json:
        document = {
            "schema": "standalone-check/v1", "command": "check",
            "ok": exit_code == 0, "exit_code": exit_code,
            "requested": [_shown(s.name) for s in chosen],
            "results": [_result_document(o) for o in outcomes],
            "not_run": [_shown(s.name) for s in chosen[len(outcomes):]],
        }
        if not _emit(document, "the check document", shown=True):
            _stderr("check_standalone: the check itself finished; only its "
                    "document didn't land\n")
            return 2
    return exit_code

if __name__ == "__main__":
    raise SystemExit(main())
