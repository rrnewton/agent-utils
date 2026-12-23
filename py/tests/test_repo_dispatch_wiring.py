"""Repository-local dispatcher and dependency-smoke wiring contracts."""

from __future__ import annotations

import importlib.util
import re
import stat
import subprocess
import sys
from pathlib import Path
from types import ModuleType


REPO_ROOT = Path(__file__).resolve().parents[2]
RUST_TOOLS = (
    "dagrun",
    "cpuset-alloc",
    "tick-hub",
    "pr-landing-planner",
    "herdr-run",
    "agentctl",
    "herdr-agent",
    "herdr-subagents",
)
PYTHON_ONLY_TOOLS = (
    "wrkviz",
    "parallel-experiment-runner",
    "run-agent-prompt",
    "agent-scratch",
    "wrkslots",
    "herdr-chat",
    "local-ci-hub",
)
# Dispatched through common/bin with no Python edition: the crate stays
# publish = false (below), and an explicit Python engine request refuses
# as an absent mirror instead of running a py/bin entrypoint.
RUST_ONLY_TOOLS = ("dirsize",)
RESOLVER_TOOLS = RUST_TOOLS + PYTHON_ONLY_TOOLS + RUST_ONLY_TOOLS
PYTHON_ENTRYPOINT_TOOLS = RUST_TOOLS + PYTHON_ONLY_TOOLS
NON_PUBLISHED_RUST_BINARIES = (
    "agent-teams",
    "agent-usage",
    "agentctl-discord-outbound",
    "agentctl-discord-plugin",
    "agentctl-slack-outbound",
    "agentctl-slack-plugin",
    "change-classify",
    "chat-subscription-fake-plugin",
    "dirsize",
    "farmd",
    "gh-paced",
    "local-ci-hub",
    "local-ci-hub-test-seam",
    "merge-queue",
    "wrkslotsd",
    "wrkvizd",
)


def _load_check_deps() -> ModuleType:
    path = REPO_ROOT / "scripts" / "check_deps.py"
    spec = importlib.util.spec_from_file_location("_repo_dispatch_check_deps", path)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_tracked_tool_links_share_the_engine_resolver() -> None:
    """Every command exposed through ``./bin`` has one tracked dispatcher target."""
    common_bin = REPO_ROOT / "common" / "bin"
    for tool in RESOLVER_TOOLS:
        link = common_bin / tool
        assert link.is_symlink(), tool
        assert link.readlink() == Path("engine-resolver"), tool
    assert {
        path.name for path in common_bin.iterdir() if path.is_symlink()
    } == set(RESOLVER_TOOLS)
    for tool in RUST_ONLY_TOOLS:
        assert not (REPO_ROOT / "py" / "bin" / tool).exists()
        assert not (REPO_ROOT / "py" / "bin" / tool).is_symlink()


def test_package_manifests_and_source_dispatchers_have_the_same_command_inventory() -> None:
    """A newly published console command cannot bypass local launch and parity topology."""

    python_commands: set[str] = set()
    for manifest in sorted((REPO_ROOT / "py").glob("*/pyproject.toml")):
        text = manifest.read_text(encoding="utf-8")
        scripts = re.search(
            r"(?ms)^\[project\.scripts\]\s*$\n(?P<body>.*?)(?=^\[|\Z)", text
        )
        assert scripts is not None, manifest
        python_commands.update(
            match.group(1)
            for match in re.finditer(r"(?m)^([A-Za-z0-9-]+)\s*=", scripts.group("body"))
        )
    assert python_commands == set(PYTHON_ENTRYPOINT_TOOLS)

    rust_commands: set[str] = set()
    non_published_rust_commands: set[str] = set()
    for manifest in sorted((REPO_ROOT / "rs").glob("*/Cargo.toml")):
        text = manifest.read_text(encoding="utf-8")
        commands = (
            non_published_rust_commands
            if re.search(r"(?m)^publish\s*=\s*false\s*$", text)
            else rust_commands
        )
        for target in re.finditer(r"(?ms)^\[\[bin\]\]\s*$\n(?P<body>.*?)(?=^\[|\Z)", text):
            name = re.search(r'(?m)^name\s*=\s*"([^"]+)"\s*$', target.group("body"))
            assert name is not None, manifest
            commands.add(name.group(1))
    assert rust_commands == set(RUST_TOOLS)
    assert non_published_rust_commands == set(NON_PUBLISHED_RUST_BINARIES)


def test_tracked_python_launchers_are_directly_executable() -> None:
    """Every ``py/bin`` link is also a valid direct source-checkout command."""
    py_bin = REPO_ROOT / "py" / "bin"
    for tool in PYTHON_ENTRYPOINT_TOOLS:
        link = py_bin / tool
        assert link.is_symlink(), tool
        target = link.resolve(strict=True)
        assert target.stat().st_mode & stat.S_IXUSR, tool
        assert target.read_bytes().startswith(b"#!/usr/bin/env python3\n"), tool

        # A hang backstop, never a startup budget (#3253). This case
        # only asks whether the link runs, and the heaviest tool,
        # wrkslots, spends about 4.4 CPU-seconds importing itself
        # cold on the Python 3.12 the hosted lanes run. Nightly 50794774776 ran this step on a four-CPU
        # runner beside the Rust workspace build, rustfmt and the
        # package contract, and fifteen wall seconds wasn't enough
        # for that import to get its CPU. The graph
        # step keeps the real ceilings (2400s wall, 300 CPU-s), so
        # this bound only has to name a launcher that never answers
        # instead of leaving the step to time out unnamed.
        completed = subprocess.run(
            [str(link), "--version"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
            timeout=300,
        )
        assert completed.returncode == 0, (
            f"{tool}: direct launcher failed with {completed.returncode}: "
            f"{completed.stderr}"
        )


def test_tracked_rust_launchers_share_the_cargo_runner() -> None:
    """Every paired Rust command resolves through one tracked source-current launcher."""
    rust_bin = REPO_ROOT / "rs" / "bin"
    runner = rust_bin / "cargo-runner"
    # #3106 launcher-bash-env-toolchain: all three dispatch scripts remove
    # BASH_ENV before bash starts, so profile startup code can't rewrite
    # the caller PATH each one is required to judge. The exact shebang is
    # the contract, since a plain `env bash` here would read BASH_ENV first.
    for script in (
        runner,
        REPO_ROOT / "common" / "bin" / "engine-resolver",
        REPO_ROOT / "common" / "bin" / "rs-source-fingerprint",
    ):
        assert script.is_file(), script
        assert script.stat().st_mode & stat.S_IXUSR, script
        assert script.read_bytes().startswith(
            b"#!/usr/bin/env -S -u BASH_ENV bash\n"
        ), script
    # wrkslotsd, wrkvizd and local-ci-hub are the tracked non-published
    # edition launchers: they ship the wrkslots, wrkviz and local-ci-hub
    # Rust editions behind WRKSLOTS_ENGINE=rust (#562),
    # WRKVIZ_ENGINE=rust (#706) and LOCAL_CI_HUB_ENGINE=rust (#2467).
    # RUST_ONLY_TOOLS are the tracked non-published Rust-only launchers.
    assert {path.name for path in rust_bin.iterdir()} == {
        "cargo-runner",
        *RUST_TOOLS,
        *RUST_ONLY_TOOLS,
        "wrkslotsd",
        "wrkvizd",
        "local-ci-hub",
    }
    for tool in (*RUST_TOOLS, *RUST_ONLY_TOOLS, "wrkslotsd", "wrkvizd", "local-ci-hub"):
        link = rust_bin / tool
        assert link.is_symlink(), tool
        assert link.readlink() == Path("cargo-runner"), tool


def test_tracked_rust_launchers_are_registered_in_runner_and_setup() -> None:
    """Every rs/bin launcher has a cargo-runner package and a setup entry.

    A symlink alone would dispatch to an "unsupported Rust tool" refusal,
    and a launcher missing from setup would be refused as unexpected.
    """
    launchers = {
        path.name
        for path in (REPO_ROOT / "rs" / "bin").iterdir()
        if path.is_symlink()
    }
    runner = (REPO_ROOT / "rs" / "bin" / "cargo-runner").read_text(encoding="utf-8")
    cases: set[str] = set()
    for line in runner.splitlines():
        match = re.fullmatch(r"  ([a-z0-9|-]+)\)", line)
        if match is not None:
            cases.update(match.group(1).split("|"))
    assert launchers <= cases
    setup = (REPO_ROOT / "setup").read_text(encoding="utf-8")
    tools = re.search(r"rust_tools=\(([^)]*)\)", setup)
    assert tools is not None
    assert launchers == set(tools.group(1).split())
    assert launchers <= set(re.findall(r"! -name ([a-z0-9-]+)", setup))


def test_dependency_smoke_covers_cpuset_companion() -> None:
    """The companion command gets every dependency-free startup probe."""
    check_deps = _load_check_deps()
    module = "dagrun.cpuset_allocator"
    assert module in check_deps.ENTRYPOINT_MODULES

    py_dir = check_deps._py_dir()
    for args in check_deps.DEPFREE_ARGS:
        assert check_deps._check_one(py_dir, module, args) is None
