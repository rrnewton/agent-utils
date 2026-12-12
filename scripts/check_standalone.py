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

The wrkslots scenario runs in a PID namespace (#2811) and its config discovery walks up from
the sandbox, where an automounted home parent can refuse the lookup inside a user namespace;
the host-temp wrapper above is the gate's form (#2383).
"""

from __future__ import annotations

import argparse
import importlib.metadata
import importlib.util
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import venv
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
PY_ROOT = REPO_ROOT / "py"

#: Directories searched for ordinary system commands, in PATH order.
SYSTEM_DIRECTORIES = ("/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin")

#: Commands the suite needs but does not install. Herdr is the suite's terminal server; a subset
#: that needs it has to say so by listing it in its own commands.
EXTERNAL_SUITE_COMMANDS = frozenset({"herdr"})


class CheckError(RuntimeError):
    """One subset failed to work on its own."""


class NoResultError(CheckError):
    """No verdict: a generous backstop ran out before the checked condition held (#1765)."""


def suite_commands() -> frozenset[str]:
    """Every command name the suite installs, read from the tree so a new tool is covered."""

    names = {entry.name for entry in (PY_ROOT / "bin").iterdir()}
    manifests = sorted((REPO_ROOT / "rs").glob("*/Cargo.toml"))
    manifests.append(REPO_ROOT / "vibe-talk" / "Cargo.toml")
    for manifest in manifests:
        section = ""
        for line in manifest.read_text(encoding="utf-8").splitlines():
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
        try:
            process = subprocess.Popen(
                argv,
                cwd=cwd or self.work,
                env=env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                start_new_session=True,
            )
        except FileNotFoundError as exc:
            raise CheckError(f"{argv[0]}: not installed in this subset's environment") from exc
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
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

    proc = subprocess.run(
        argv,
        env={**os.environ, "PIP_DISABLE_PIP_VERSION_CHECK": "1", "PIP_NO_INPUT": "1"},
        text=True,
        capture_output=True,
        check=False,
        timeout=300,
    )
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
            capture_output=True,
            check=False,
            timeout=60,
        )
    except subprocess.TimeoutExpired as exc:
        raise NoResultError(
            "unshare probe produced no result within the 60s backstop (#2811)"
        ) from exc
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
        print(
            f"check_standalone: PID namespace unavailable ({probe}); running "
            f"the {subset.name} scenario host-wide under "
            "WRKSLOTS_TEST_ALLOW_HOST_CENSUS=1, so its process census "
            "scales with the host",
            file=sys.stderr,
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
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
    except FileNotFoundError as exc:
        raise CheckError(f"namespace scenario runner could not start: {exc}") from exc
    try:
        stdout, stderr = process.communicate(timeout=_REMOVE_BACKSTOP_SECONDS + 300)
    except subprocess.TimeoutExpired as exc:
        os.killpg(process.pid, signal.SIGKILL)
        process.communicate()
        raise NoResultError(
            f"{subset.name} scenario produced no result within the "
            f"{_REMOVE_BACKSTOP_SECONDS + 300}s runner backstop"
        ) from exc
    if process.returncode == 75:
        raise NoResultError(stdout + stderr)
    if process.returncode != 0:
        raise CheckError(
            f"{subset.name} scenario in its PID namespace: exit "
            f"{process.returncode}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
    if stderr.strip():
        # Surface namespace-init warnings (slow cleanup) in the step log.
        print(
            f"check_standalone: {subset.name} namespace stderr:\n{stderr}",
            file=sys.stderr,
        )


def _scenario_main(subset_name: str, root: Path) -> int:
    """Run one subset's scenario inside its PID namespace (runner entry point)."""

    if os.getppid() != 1:
        # The namespace init is PID 1 and this runner is its primary
        # child; anything else means the scenario is not namespaced.
        print(
            "check_standalone: FAIL: scenario runner is not in its PID "
            f"namespace (ppid={os.getppid()})",
            file=sys.stderr,
        )
        return 1
    subset = next(item for item in SUBSETS if item.name == subset_name)
    found_site = subprocess.run(
        [sys.executable, "-I", "-c", "import sysconfig; print(sysconfig.get_paths()['purelib'])"],
        text=True, capture_output=True, check=True, timeout=60,
    )
    box = Sandbox(root, Path(found_site.stdout.strip()), _sandbox_env(root))
    try:
        subset.scenario(box)
    except NoResultError as exc:
        print(f"check_standalone: NO_RESULT: {subset.name}: {exc}", file=sys.stderr)
        return 75
    except (CheckError, OSError, subprocess.SubprocessError) as exc:
        print(f"check_standalone: FAIL: {subset.name}: {exc}", file=sys.stderr)
        return 1
    return 0


def _sandbox(subset: Subset, root: Path) -> Sandbox:
    every_command = suite_commands()
    unknown = set(subset.commands) - every_command
    _require(not unknown, f"{subset.name}: commands not in the suite inventory: {sorted(unknown)}")

    environment = root / "venv"
    venv.EnvBuilder(with_pip=False, system_site_packages=False, symlinks=True).create(environment)
    python = environment / "bin" / "python"
    found_site = subprocess.run(
        [str(python), "-I", "-c", "import sysconfig; print(sysconfig.get_paths()['purelib'])"],
        text=True, capture_output=True, check=True, timeout=60,
    )
    site = Path(found_site.stdout.strip())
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
        shebang = (environment / "bin" / command).read_text(encoding="utf-8").splitlines()[0]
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


def check(subset: Subset, keep: bool) -> float:
    """Install one subset, prove it is alone, run its quickstart and scenario."""

    started = time.monotonic()
    root = Path(tempfile.mkdtemp(prefix=f"standalone-{subset.name}-"))
    try:
        box = _sandbox(subset, root)
        for command in subset.commands:
            guide = box.run([command, "quickstart"])
            _require(bool(guide.strip()), f"{command} quickstart printed nothing")
        _run_scenario(box, subset)
    finally:
        if keep:
            print(f"check_standalone: kept {root}", file=sys.stderr)
        else:
            shutil.rmtree(root, ignore_errors=True)
    return time.monotonic() - started


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Install one subset of the suite alone in a clean environment and run its quickstart "
            "workflow. With no --subset, every subset is checked."
        )
    )
    parser.add_argument(
        "--subset",
        action="append",
        choices=[subset.name for subset in SUBSETS],
        help="subset to check; repeat for several (default: all)",
    )
    parser.add_argument("--list", action="store_true", help="list the subsets and exit")
    parser.add_argument(
        "--keep", action="store_true", help="keep each subset's temporary directory for inspection"
    )
    parser.add_argument(
        "--run-scenario",
        choices=[subset.name for subset in SUBSETS],
        help="run one subset's scenario in an existing sandbox (namespace runner entry point)",
    )
    parser.add_argument("--root", type=Path, help="sandbox root for --run-scenario")
    arguments = parser.parse_args(argv)
    if arguments.run_scenario:
        if arguments.root is None:
            parser.error("--run-scenario needs --root")
        return _scenario_main(arguments.run_scenario, arguments.root)
    if arguments.list:
        for subset in SUBSETS:
            print(f"{subset.name}: {subset.summary}")
        return 0
    chosen = [s for s in SUBSETS if not arguments.subset or s.name in arguments.subset]
    for subset in chosen:
        try:
            elapsed = check(subset, arguments.keep)
        except NoResultError as exc:
            print(f"check_standalone: NO_RESULT: {subset.name}: {exc}", file=sys.stderr)
            return 75
        except (CheckError, OSError, subprocess.SubprocessError) as exc:
            print(f"check_standalone: FAIL: {subset.name}: {exc}", file=sys.stderr)
            return 1
        print(f"check_standalone: {subset.name}: OK ({elapsed:.1f}s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
