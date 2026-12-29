"""Structural guards for the composed repository validation graph."""

from __future__ import annotations

import ast
import functools
import hashlib
import importlib.util
import json
import os
import re
import shlex
import subprocess
import sys
import time
from collections import Counter
from collections.abc import Callable
from pathlib import Path
from types import ModuleType

import pytest

from dagrun.io import dag_from_path
from dagrun.scheduler import cap_config_max_cpus


SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
sys.path.insert(0, str(SCRIPTS))

from validate import (  # noqa: E402
    ALL_GROUPS,
    GROUP_LABELS,
    FileDiff,
    explicit_group_steps,
    parse_groups,
    selected_graph,
    selected_timing_gates,
    selection_for,
)
from dagrun.cli import _select_steps_by_labels  # noqa: E402


REPO_ROOT = Path(__file__).resolve().parents[2]
DOCS_STEP = "repository.docs.embedded-userguides"
RUST_BUILD_STEP = "repository.build.rust-launchers"


def _example_checker() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "_dagrun_example_checker_under_test", SCRIPTS / "check_dagrun_examples.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _listed(command: str) -> set[str]:
    completed = subprocess.run(
        [sys.executable, *command.split()],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    assert completed.returncode == 0, completed.stderr
    return {line.split(" ", 1)[0] for line in completed.stdout.splitlines() if line}


def _flag_values(command: str, flag: str) -> list[str]:
    tokens = shlex.split(command)
    return [tokens[index + 1] for index, token in enumerate(tokens[:-1]) if token == flag]


def _workspace_members() -> dict[str, str]:
    """Each workspace member's directory under `rs/`, by package name."""
    workspace = (REPO_ROOT / "rs/Cargo.toml").read_text(encoding="utf-8")
    members_text = workspace.split("members = [", 1)[1].split("]", 1)[0]
    members = [line.strip().strip('",') for line in members_text.splitlines() if '"' in line]
    directories: dict[str, str] = {}
    for member in members:
        manifest = (REPO_ROOT / "rs" / member / "Cargo.toml").read_text(encoding="utf-8")
        package = manifest.split("[package]", 1)[1].split("[", 1)[0]
        name_line = next(line for line in package.splitlines() if line.startswith("name = "))
        directories[name_line.split('"', 2)[1]] = member
    return directories


def _workspace_crates() -> set[str]:
    return set(_workspace_members())


def test_package_nodes_cover_every_artifact_once_after_generated_docs() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    python_steps = [
        step for step in config.steps if "scripts/check_python_packages.py" in step.cmd
    ]
    rust_steps = [
        step for step in config.steps if "scripts/check_rust_packages.py" in step.cmd
    ]

    python_projects = Counter(
        project for step in python_steps for project in _flag_values(step.cmd, "--project")
    )
    rust_crates = Counter(
        crate for step in rust_steps for crate in _flag_values(step.cmd, "--crate")
    )

    assert python_projects == Counter(
        {name: 1 for name in _listed("scripts/check_python_packages.py --list-projects")}
    )
    assert rust_crates == Counter(
        {name: 1 for name in _listed("scripts/check_rust_packages.py --list-crates")}
    )
    assert all(DOCS_STEP in step.deps for step in python_steps)
    assert all(RUST_BUILD_STEP in step.deps for step in rust_steps)
    build = next(step for step in config.steps if step.tag == RUST_BUILD_STEP)
    assert DOCS_STEP in build.deps


def test_javascript_validation_entrypoints_are_owned_once() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    commands = "\n".join(step.cmd for step in config.steps)

    # Playwright discovers every *.spec.js file. Every standalone *.test.cjs benchmark is instead
    # required to occur exactly once in a graph command, so adding a third cannot pass silently.
    playwright = (REPO_ROOT / "py/tests/js/browser/playwright.config.cjs").read_text(
        encoding="utf-8"
    )
    assert "*.spec.js" in playwright
    assert list((REPO_ROOT / "py/tests/js/browser").glob("*.spec.js"))
    benchmark_suites = sorted(
        (REPO_ROOT / "py/tests/js/browser").glob("*.test.cjs")
    )
    assert benchmark_suites
    for path in benchmark_suites:
        suite = path.name
        assert commands.count(suite) == 1

    # The vibe page suites are owned by their Rust cargo-test harnesses. Running them directly in
    # the graph as well would double their several-hundred-case cost. The app page's suite is the one
    # the graph runs straight through node, in slices, with its harness skipped by the unit step
    # (`test_the_app_page_suite_runs_once_beside_the_rust_suites`, `test-time-vibe-talk`).
    harnesses = [
        path.read_text(encoding="utf-8")
        for path in sorted((REPO_ROOT / "vibe-talk/tests").glob("*.rs"))
    ]
    # The page modules' own suites sit a directory down (tests/js/<layer>/<area>.test.mjs), and
    # two layers can share an area's name, so a suite is named by its path under tests/js.
    vibe_root = REPO_ROOT / "vibe-talk/tests/js"
    vibe_suites = sorted(vibe_root.rglob("*.test.mjs"))
    assert vibe_suites
    for path in vibe_suites:
        suite = f"tests/js/{path.relative_to(vibe_root).as_posix()}"
        assert sum(suite in harness for harness in harnesses) == 1
        if suite != "tests/js/voice_page.test.mjs":
            assert suite not in commands


def test_rust_and_cross_nodes_cover_their_registries_once() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    rust_tests = Counter(
        crate
        for step in config.steps
        if step.tag.startswith("rust.")
        for crate in _flag_values(step.cmd, "-p")
    )
    # A ``--only-kind`` node (#2388 cross.dagrun.live-scope) runs only the checks the full node
    # of the same tool skips with that kind; it complements that node and is not a second copy.
    cross_tools = Counter(
        tool
        for step in config.steps
        if step.tag.startswith("cross.") and "--only-kind" not in step.cmd
        for tool in _flag_values(step.cmd, "--tool")
    )
    complement_tools = {
        tool
        for step in config.steps
        if step.tag.startswith("cross.") and "--only-kind" in step.cmd
        for tool in _flag_values(step.cmd, "--tool")
    }
    assert complement_tools == {"dagrun", "cpuset-alloc"}
    assert complement_tools <= set(cross_tools)

    assert rust_tests == Counter({name: 1 for name in _workspace_crates()})
    listed = _listed("cross/differential.py --list-tools")
    # Every tool is covered; agentctl is sharded by group into three nodes
    # whose --shard values together cover 0/3, 1/3, 2/3 exactly once.
    assert {name for name, count in cross_tools.items() if count >= 1} == set(listed)
    assert all(count == 1 for name, count in cross_tools.items() if name != "agentctl")
    agentctl_shards = sorted(
        shard
        for step in config.steps
        if step.tag.startswith("cross.") and "agentctl" in _flag_values(step.cmd, "--tool")
        for shard in _flag_values(step.cmd, "--shard")
    )
    assert agentctl_shards == ["0/3", "1/3", "2/3"]


def test_only_the_release_build_step_builds_the_release_binary() -> None:
    # #1055: a check that builds the release binary inside its own memory cap is
    # OOM-killed on a stale tree; every consumer depends on the one build step.
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    builders = [
        step.tag for step in config.steps
        if step.tag.startswith("vibe-talk.") and "cargo build --release" in step.cmd
    ]
    assert builders == ["vibe-talk.build.release"], builders
    documents = config.by_tag()["vibe-talk.check.documents-browser"]
    assert "vibe-talk.build.release" in documents.deps
    # The walks run `vibe-talk/target/release/vibe-talk` by that path, while
    # a slot box exports CARGO_TARGET_DIR for its own cache root (#2946).
    # An unpinned build step therefore builds today's binary somewhere
    # else and leaves the walks an earlier checkout's, which is how a gate
    # photographed a page without the toggle it was gating and waited on
    # a server with no render stamp. Every vibe-talk cargo step names the
    # workspace's own target, the screenshot launcher included, so the
    # binary built and the binary run can't be two different builds.
    unpinned = [
        step.tag for step in config.steps
        if step.tag.startswith("vibe-talk.")
        and re.search(r"\bcargo (?:build|test|clippy|check)\b", step.cmd)
        and "--target-dir target" not in step.cmd
    ]
    assert unpinned == [], unpinned
    launcher = (REPO_ROOT / "vibe-talk/scripts/run.sh").read_text(encoding="utf-8")
    builds = [line for line in launcher.splitlines() if "cargo build --release" in line]
    assert builds, "run.sh no longer builds the server it photographs"
    assert '--target-dir "$VIBE_TALK_DIR/target"' in launcher
    # The make targets that build or check vibe-talk outside the graph owe
    # the same pin: they run `target/release` by path too, and clippy
    # sharing another cache is how the two builds drift apart again.
    makefiles = [REPO_ROOT / "vibe-talk/Makefile",
                 *sorted((REPO_ROOT / "vibe-talk/tests/dag.d").glob("*.mk"))]
    unpinned_make = [
        f"{path.relative_to(REPO_ROOT)}: {line.strip()}"
        for path in makefiles for line in path.read_text(encoding="utf-8").splitlines()
        if line.startswith("\t")
        and re.search(r"\bcargo (?:build|test|clippy|check)\b", line)
        and "--target-dir target" not in line
    ]
    assert unpinned_make == [], unpinned_make


def test_timing_browser_steps_hold_every_browser_slot() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    by_tag = config.by_tag()
    tag = "vibe-talk.check.fold-latency-browser"
    assert by_tag[tag].hint.resources.get("browser") == config.resource_caps["browser"], tag
    # Since #1250, read-aloud-blocks judges behaviour and only prints its audio-clock gaps,
    # so it no longer owns every browser slot; keep that from drifting back by accident.
    blocks = "vibe-talk.check.read-aloud-blocks-browser"
    assert by_tag[blocks].hint.resources.get("browser") == 1, blocks


def test_screenshot_shards_cover_every_profile_once() -> None:
    # The screenshot walk is sharded by device profile so no step holds every browser
    # slot: together the shards' --profiles lists are the harness's whole profile set,
    # each profile exactly once, and each shard holds one browser slot.
    import re

    text = (REPO_ROOT / "vibe-talk/scripts/screenshots.py").read_text(encoding="utf-8")
    block = text.split("PROFILES: tuple[Profile, ...] = (", 1)[1].split("\n)\n", 1)[0]
    profiles = set(re.findall(r'name="([a-z0-9-]+)"', block))
    by_tag = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    shards = {
        tag: step
        for tag, step in by_tag.items()
        if tag.startswith("vibe-talk.shots.screenshots-")
    }
    assert shards, "no screenshot shard steps"
    covered: list[str] = []
    for tag, step in shards.items():
        assert step.hint.resources.get("browser") == 1, tag
        named = _flag_values(step.cmd, "--profiles")
        assert len(named) == 1, f"{tag} passes --profiles {named}, not one list"
        covered += named[0].split(",")
    assert sorted(covered) == sorted(profiles), \
        f"shards cover {sorted(covered)}, the harness has {sorted(profiles)}"


def test_no_step_listens_on_a_fixed_port_unless_it_runs_alone() -> None:
    # #1037 shots-port-collision: two gates run at once, each its own dagrun, so no resource
    # cap serializes a port between them. A step that names a fixed port collides with the
    # same step of another gate; ports are chosen at run time (bound to port 0, or claimed by
    # run.sh --screenshots). Only a gate-exclusive step, which runs alone, may name one.
    import re

    fixed = re.compile(r"\b[A-Z_]*PORT=\d+|--(?:[a-z]+-)?port[= ]\d+")
    offenders = {
        tag: fixed.findall(step.cmd)
        for tag, step in dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag().items()
        if "gate-exclusive" not in step.labels and fixed.search(step.cmd)
    }
    assert not offenders, f"steps name fixed listening ports: {offenders}"


def test_wrkslots_shards_cover_sixteen_way_partition() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    per_step = {
        step.tag: set(_flag_values(step.cmd, "--shard"))
        for step in config.steps
        if step.tag.startswith("python.wrkslots.shard-")
    }
    # #2685 slice 2 took the fallback away, so a command names its shard once.
    assert all(len(values) == 1 for values in per_step.values()), per_step
    shards = sorted(value for values in per_step.values() for value in values)
    assert shards == sorted(f"{index}/16" for index in range(16))


def test_wrkslots_shards_run_in_a_pid_namespace_and_the_host_step_runs_the_rest() -> None:
    """#2065 (owner rule 346): the sixteen non-lifecycle wrkslots shards run in their own PID and
    user namespace with a private /proc (the lifecycle shards' unprivileged wrapper: no sudo, no
    root mounts), so a removal census reads only the shard's processes; they deselect the
    ordinary_environment cases, which python.wrkslots.host-0..2 run on the host (under the
    host-lifecycle cap), so no case is lost."""
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    steps = {step.tag: step for step in config.steps if step.tag.startswith("python.wrkslots.")}
    shards = [step for tag, step in steps.items() if tag.startswith("python.wrkslots.shard-")]
    assert len(shards) == 16
    for step in shards:
        assert "unshare --user --map-root-user --pid --fork --mount-proc" in step.cmd, step.tag
        assert "scripts/pid_namespace_init.py" in step.cmd, step.tag
        assert "-m 'not ordinary_environment'" in step.cmd, step.tag
        assert "sudo" not in step.cmd and "WRKSLOTS_ALLOW_ROOT_TESTS" not in step.cmd, step.tag
        assert "validation-python-namespace-tests" in step.labels, step.tag
    hosts = sorted(tag for tag in steps if tag.startswith("python.wrkslots.host-"))
    assert hosts == [f"python.wrkslots.host-{index}" for index in range(3)]
    assert sorted(value for tag in hosts for value in _flag_values(steps[tag].cmd, "--shard")) == [
        f"{index}/3" for index in range(3)
    ]
    for tag in hosts:
        host = steps[tag]
        assert "-m ordinary_environment" in host.cmd and "--component wrkslots" in host.cmd, tag
        assert "unshare" not in host.cmd, tag
        assert host.hint.resources.get("host-lifecycle") == 1, tag


def test_namespace_shards_have_no_identity_fallback() -> None:
    """#2685 slice 2: a namespace shard that can't get a namespace is red.

    The old command probed unshare with its stderr discarded and ran the same
    shard as an ordinary identity-namespace user when the probe failed, so
    the step kept its namespace name while its exclusion fixture reached
    real sudo. Each shard execs unshare directly now. That leaves the reason
    where a reader can see it, since a missing program answers through
    with-private-tmp and a denied namespace prints unshare's own words, and
    it can't turn into different coverage behind a green step.
    """

    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    shards = [
        step for step in config.steps if "validation-python-namespace-tests" in step.labels
    ]
    assert sorted(step.tag for step in shards) == sorted(
        [f"python-lifecycle.namespace.shard-{index}" for index in range(6)]
        + [f"python.wrkslots.shard-{index}" for index in range(16)]
    )
    for step in shards:
        cmd = " ".join(step.cmd.split())
        assert cmd.count("unshare --user --map-root-user --pid --fork --mount-proc") == 1, cmd
        assert "exec " in cmd and "with-private-tmp --host-temp unshare " in cmd, cmd
        assert "scripts/pid_namespace_init.py --" in cmd, cmd
        assert "-m 'not ordinary_environment'" in cmd, cmd
        assert len(_flag_values(step.cmd, "--shard")) == 1, cmd
        for fallback in ("command -v unshare", "mount-proc true", "else", "if ", "||", "2>/dev/null"):
            assert fallback not in cmd, (step.tag, fallback, cmd)
    # make test keeps a fallback for a developer without namespaces, but it
    # isn't silent any more, and its comment can't claim coverage doesn't move.
    makefile = (REPO_ROOT / "Makefile").read_text(encoding="utf-8")
    assert "make test: unshare is unavailable" in makefile
    assert "availability changes cost, never coverage" not in makefile


def test_wrkslots_component_selection_includes_every_lifecycle_shard() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    lifecycle = [
        step for step in config.steps if step.tag.startswith("python-lifecycle.")
    ]

    assert len(lifecycle) == 9
    assert all("component-wrkslots" in step.labels for step in lifecycle)


def test_every_example_is_validated_under_both_dagrun_engines() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    example_steps = [
        step for step in config.steps if "scripts/check_dagrun_examples.py" in step.cmd
    ]

    assert Counter(
        engine for step in example_steps for engine in _flag_values(step.cmd, "--engine")
    ) == Counter({"python": 1, "rust": 1})
    assert all(step.delegated_children for step in example_steps)
    assert all(step.jobs_env == "AGENT_UTILS_VALIDATION_JOBS" for step in example_steps)

    differential = config.by_tag()["cross.dagrun.differential"]
    assert differential.jobs_env == "AGENT_UTILS_VALIDATION_JOBS"
    assert differential.hint.preferred_inner_jobs == 8
    assert all(step.hint.preferred_inner_jobs == 8 for step in example_steps)


def test_full_validation_graph_can_be_honestly_capped_to_four_cpus() -> None:
    capped = cap_config_max_cpus(dag_from_path(REPO_ROOT / "validation.dag.yaml"), 4)
    oversized = [
        (step.tag, step.hint.preferred_inner_jobs)
        for step in capped.steps
        if step.skip_reason is None
        and step.hint.preferred_inner_jobs is not None
        and step.hint.preferred_inner_jobs > 4
    ]
    assert oversized == []


def test_fixed_width_example_has_the_documented_narrow_runner_refusal() -> None:
    environment = os.environ.copy()
    python_path = str(REPO_ROOT / "py")
    inherited = environment.get("PYTHONPATH")
    environment["PYTHONPATH"] = (
        os.pathsep.join((python_path, inherited)) if inherited else python_path
    )
    completed = subprocess.run(
        [
            sys.executable,
            "-m",
            "dagrun",
            "run",
            "--dag",
            "examples/05-inner-jobs.json",
            "--max-cpus",
            "4",
            "--unsafe-no-cgroups",
            "--no-profile",
            "--no-profile-feedback",
        ],
        cwd=REPO_ROOT,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )

    assert completed.returncode == 2
    assert "cannot lower guest parallelism" in completed.stderr
    assert "build.app (preferred_inner_jobs=8)" in completed.stderr


def test_example_checker_accepts_the_documented_narrow_refusal(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    checker = _example_checker()
    example = tmp_path / "05-inner-jobs.json"
    example.write_text("{}", encoding="utf-8")
    calls: list[tuple[list[str], dict[str, object]]] = []
    profile_widths: list[int] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(
            argv,
            2,
            stdout="",
            stderr=(
                "dagrun: run: --max-cpus 4 cannot lower guest parallelism for step(s) "
                "that offer no width channel: build.app (preferred_inner_jobs=8)"
            ),
        )

    def fake_profile(
        _command: list[str], _environment: dict[str, str], *, validation_jobs: int
    ) -> None:
        profile_widths.append(validation_jobs)

    monkeypatch.setenv("AGENT_UTILS_VALIDATION_JOBS", "4")
    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 16)
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)
    monkeypatch.setattr(checker, "_profile_smoke", fake_profile)

    assert checker.main(["--engine", "python"]) == 0
    assert calls[0][0][-2:] == ["--max-cpus", "4"]
    assert calls[0][1]["capture_output"] is True
    assert profile_widths == [4]


def test_example_checker_runs_fixed_width_example_at_full_strength(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    checker = _example_checker()
    example = tmp_path / "05-inner-jobs.json"
    example.write_text("{}", encoding="utf-8")
    calls: list[tuple[list[str], dict[str, object]]] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(argv, 0)

    monkeypatch.setenv("AGENT_UTILS_VALIDATION_JOBS", "8")
    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 16)
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)
    monkeypatch.setattr(checker, "_profile_smoke", lambda *args, **kwargs: None)

    assert checker.main(["--engine", "rust"]) == 0
    assert calls[0][0][-2:] == ["--max-cpus", "8"]
    assert calls[0][1]["capture_output"] is False


def test_example_checker_rejects_a_post_spawn_fixed_width_failure(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    checker = _example_checker()
    example = tmp_path / "05-inner-jobs.json"
    example.write_text("{}", encoding="utf-8")

    def fake_run(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(
            argv,
            2,
            stdout="[build] make -j8 build\n",
            stderr=(
                "dagrun: run: --max-cpus 4 cannot lower guest parallelism for step(s) "
                "that offer no width channel: build.app (preferred_inner_jobs=8)"
            ),
        )

    monkeypatch.setenv("AGENT_UTILS_VALIDATION_JOBS", "4")
    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 16)
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)

    assert checker.main(["--engine", "python"]) == 1


def test_example_checker_width_parser_is_strict_and_effective_cap_aware() -> None:
    checker = _example_checker()
    assert checker._validation_jobs({}, effective_jobs=4) == 4
    assert checker._validation_jobs(
        {"AGENT_UTILS_VALIDATION_JOBS": "3"}, effective_jobs=4
    ) == 3
    with pytest.raises(ValueError, match="must be a positive integer"):
        checker._validation_jobs(
            {"AGENT_UTILS_VALIDATION_JOBS": "+4"}, effective_jobs=16
        )


def test_example_checker_strips_its_width_control_from_nested_engines(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    checker = _example_checker()
    monkeypatch.setenv("AGENT_UTILS_VALIDATION_JOBS", "4")
    _command, environment = checker._engine("rust")
    assert "AGENT_UTILS_VALIDATION_JOBS" not in environment


def test_fixed_memory_example_has_the_documented_small_runner_refusal(
    tmp_path: Path,
) -> None:
    checker = _example_checker()
    sweep_root = tmp_path / "sweep"
    sweep_root.mkdir()
    environment = os.environ.copy()
    python_path = str(REPO_ROOT / "py")
    inherited = environment.get("PYTHONPATH")
    environment["PYTHONPATH"] = (
        os.pathsep.join((python_path, inherited)) if inherited else python_path
    )
    environment["DAGRUN_CARGO_SWEEP_ROOT"] = str(sweep_root)
    budget = 1 << 30
    completed = subprocess.run(
        [
            sys.executable,
            "-m",
            "dagrun",
            "run",
            "--dag",
            "examples/08-dagrun-clean-build-sweep.yaml",
            "--max-cpus",
            "4",
            "--max-mem",
            str(budget),
            "--unsafe-no-cgroups",
            "--no-profile",
            "--no-profile-feedback",
        ],
        cwd=REPO_ROOT,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )

    combined = completed.stdout + completed.stderr
    assert checker._is_documented_memory_refusal(
        completed.returncode, combined, budget=budget
    )
    # The refusal is pre-spawn: the guest never created a build target directory.
    assert list(sweep_root.iterdir()) == []


@pytest.mark.parametrize("engine", ["python", "rust"])
def test_example_checker_accepts_the_documented_memory_refusal(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, engine: str
) -> None:
    checker = _example_checker()
    example = tmp_path / "08-dagrun-clean-build-sweep.yaml"
    example.write_text("{}", encoding="utf-8")
    calls: list[tuple[list[str], dict[str, object]]] = []
    # A realistic 16 GiB total-memory runner reports a little under the binary
    # 16 GiB hard cap once firmware and kernel reservations are subtracted.
    budget = checker.FIXED_MEMORY_BYTES - (512 << 20)

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(
            argv,
            2,
            stdout="",
            stderr=(
                f"dagrun: --max-mem {budget}: REFUSED — minimum runnable footprint "
                f"{checker.FIXED_MEMORY_BYTES} bytes cannot fit safely within "
                f"budget {budget} bytes"
            ),
        )

    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 4)
    monkeypatch.setattr(checker, "_effective_memory_budget_bytes", lambda: budget)
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)
    monkeypatch.setattr(checker, "_profile_smoke", lambda *args, **kwargs: None)

    assert checker.main(["--engine", engine]) == 0
    assert calls[0][0][-4:] == [
        "--max-cpus",
        "4",
        "--max-mem",
        str(budget),
    ]
    assert calls[0][1]["capture_output"] is True


def test_example_checker_runs_fixed_memory_example_at_full_strength(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    checker = _example_checker()
    example = tmp_path / "08-dagrun-clean-build-sweep.yaml"
    example.write_text("{}", encoding="utf-8")
    calls: list[tuple[list[str], dict[str, object]]] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(argv, 0)

    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 4)
    monkeypatch.setattr(
        checker, "_effective_memory_budget_bytes", lambda: checker.FIXED_MEMORY_BYTES
    )
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)
    monkeypatch.setattr(checker, "_profile_smoke", lambda *args, **kwargs: None)

    assert checker.main(["--engine", "python"]) == 0
    assert "--max-mem" not in calls[0][0]
    assert calls[0][1]["capture_output"] is False


@pytest.mark.parametrize(
    ("returncode", "stdout", "stderr"),
    [
        # The guest started before failing: not a pre-spawn refusal.
        (
            2,
            "[build.dagrun] START clean release build of the dagrun binary\n",
            "REFUSED — minimum runnable footprint 17179869184 bytes cannot fit "
            "safely within budget 1073741824 bytes",
        ),
        # A quiet success on a too-small runner would be a silent skip.
        (0, "", ""),
        # A refusal for some other graph (smaller footprint) is not this contract.
        (
            2,
            "",
            "REFUSED — minimum runnable footprint 4294967296 bytes cannot fit "
            "safely within budget 1073741824 bytes",
        ),
    ],
)
def test_example_checker_rejects_non_refusal_memory_outcomes(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    returncode: int,
    stdout: str,
    stderr: str,
) -> None:
    checker = _example_checker()
    example = tmp_path / "08-dagrun-clean-build-sweep.yaml"
    example.write_text("{}", encoding="utf-8")

    def fake_run(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(argv, returncode, stdout=stdout, stderr=stderr)

    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 4)
    monkeypatch.setattr(checker, "_effective_memory_budget_bytes", lambda: 1 << 30)
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)

    assert checker.main(["--engine", "python"]) == 1


def test_example_checker_memory_budget_uses_the_smaller_honest_signal() -> None:
    checker = _example_checker()
    gib = 1 << 30
    assert checker._memory_budget_bytes(cgroup_cap=8 * gib, mem_total=16 * gib) == 8 * gib
    assert checker._memory_budget_bytes(cgroup_cap=32 * gib, mem_total=16 * gib) == 16 * gib
    assert checker._memory_budget_bytes(cgroup_cap=None, mem_total=16 * gib) == 16 * gib
    assert checker._memory_budget_bytes(cgroup_cap=8 * gib, mem_total=None) == 8 * gib
    assert checker._memory_budget_bytes(cgroup_cap=None, mem_total=None) is None
    # An unknown budget must not be treated as a small one: without a signal the
    # checker runs the example rather than claiming a refusal it cannot prove.
    assert not checker._expected_memory_refusal("08-dagrun-clean-build-sweep.yaml", None)
    assert checker._expected_memory_refusal(
        "08-dagrun-clean-build-sweep.yaml", checker.FIXED_MEMORY_BYTES - 1
    )
    assert not checker._expected_memory_refusal(
        "08-dagrun-clean-build-sweep.yaml", checker.FIXED_MEMORY_BYTES
    )
    assert not checker._expected_memory_refusal("05-inner-jobs.json", 1)


def test_example_checker_memory_refusal_matcher_bounds_the_named_budget() -> None:
    checker = _example_checker()
    refusal = (
        "dagrun: --max-mem 1073741824: REFUSED — minimum runnable footprint "
        "17179869184 bytes cannot fit safely within budget {budget} bytes"
    )
    # The engine may name a tighter inherited ceiling than the harness passed.
    assert checker._is_documented_memory_refusal(
        2, refusal.format(budget=1 << 29), budget=1 << 30
    )
    # A named budget above what the harness passed is not this run's refusal.
    assert not checker._is_documented_memory_refusal(
        2, refusal.format(budget=1 << 31), budget=1 << 30
    )
    # A named budget at the hard cap would have admitted the step.
    assert not checker._is_documented_memory_refusal(
        2, refusal.format(budget=checker.FIXED_MEMORY_BYTES), budget=1 << 34
    )


def test_example_checker_ancestor_cap_walk_finds_the_tightest_slice(
    tmp_path: Path,
) -> None:
    checker = _example_checker()
    root = tmp_path / "cgroup"
    leaf = root / "user.slice" / "runner.scope" / "step"
    leaf.mkdir(parents=True)
    (root / "memory.max").write_text("max\n", encoding="utf-8")
    (root / "user.slice" / "memory.max").write_text(
        f"{12 << 30}\n", encoding="utf-8"
    )
    (root / "user.slice" / "runner.scope" / "memory.max").write_text(
        "max\n", encoding="utf-8"
    )
    (leaf / "memory.max").write_text(f"{16 << 30}\n", encoding="utf-8")
    proc = tmp_path / "cgroup-proc"
    proc.write_text("0::/user.slice/runner.scope/step\n", encoding="utf-8")

    assert (
        checker._ancestor_memory_cap_bytes(cgroup_root=root, proc_cgroup=proc)
        == 12 << 30
    )
    proc.write_text("0::/\n", encoding="utf-8")
    assert checker._ancestor_memory_cap_bytes(cgroup_root=root, proc_cgroup=proc) is None


def test_timing_gates_cover_every_runner_family() -> None:
    gates = set(selected_timing_gates(frozenset(), frozenset(), all_contract=True))
    # One representative per runner family in #27 cross-runner-test-timing.
    assert {
        "python.dagrun.shard-0",  # pytest shards
        "python-lifecycle.namespace.shard-0",  # lifecycle shards
        "python.repository-infrastructure.validation-graph",  # separate suites
        "rust.dagrun.test",  # Rust/libtest via run-cargo
        "vibe-talk.test.unit",  # application cargo suites
        "timeline.browser.functional",  # JavaScript/browser (Playwright)
        "timeline.browser.benchmark",  # JavaScript/browser (node:test)
        "cross.dagrun.differential",  # cross-language
        "cross.dagrun.cpu-footprint",  # cross pytest
        "packages.python.dagrun",  # Python packages
        "rust-packages.rust.dagrun",  # Rust packages
        "examples.run.python",  # examples, Python engine
        "examples.run.rust",  # examples, Rust engine
    } <= gates
    # These differentials keep their own counts and emit no per-check record;
    # expecting one would fail every green run.
    assert "cross.agentctl.differential" not in gates
    assert "cross.agentctl.herdr-agent-differential" not in gates
    # Self-tests of the runners themselves are not case inventories.
    assert "repository.hygiene.pytest-sharder" not in gates
    assert "repository.hygiene.component-manifest" not in gates


def test_fixed_memory_contract_matches_example_and_gate_hints() -> None:
    checker = _example_checker()
    example = dag_from_path(REPO_ROOT / "examples" / checker.FIXED_MEMORY_EXAMPLE)
    assert {step.hint.hard_mem_max_bytes for step in example.steps} == {
        checker.FIXED_MEMORY_BYTES
    }

    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    example_steps = [
        step for step in config.steps if "scripts/check_dagrun_examples.py" in step.cmd
    ]
    # The gate still advertises (and must be delegated) the full hard cap: the
    # small-runner path documents a refusal, it does not shrink the envelope.
    assert {step.hint.hard_mem_max_bytes for step in example_steps} == {
        checker.FIXED_MEMORY_BYTES
    }


def _selected_tags_for_paths(paths: list[str]) -> set[str]:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    groups, _because, components, _component_because = selection_for(paths)
    labels = [GROUP_LABELS[group] for group in groups]
    labels.extend(f"component-{component}" for component in components)
    selected = _select_steps_by_labels(config, labels)
    return {step.tag for step in selected.steps}


def test_the_definition_loop_fixtures_select_the_other_side() -> None:
    """#3455: the recorded loop has no cross-crate dependency, so
    freshness plus placement does the work, in that order. A producer
    change selects its own suite and turns the exact fixture check
    red, and regenerating then touches a path on the consumer's side,
    which adds the other suite to the same diff.

    Placement alone promises less than that, and this test says so
    rather than leaving the READMEs to overclaim. Either fixture on
    its own selects only its consumer, so a hand-edited fixture
    doesn't run the side that generated it. The files also have to
    exist: selection answers just as happily for a path nobody wrote.
    """
    requests = "rs/agentctl/tests/fixtures/definition-request/producer-transcript.json"
    answers = "vibe-talk/tests/fixtures/definition_answers.json"
    for fixture in (requests, answers):
        assert (REPO_ROOT / fixture).is_file(), fixture
        # A fixture nobody can parse isn't a loop either.
        json.loads((REPO_ROOT / fixture).read_text(encoding="utf-8"))
    bridge = {
        "rust.agentctl.test",
        "rust.chat-subscription.slack",
        "rust.chat-subscription.discord",
    }
    groups, _b, components, _cb = selection_for([requests])
    assert "agentctl" in components
    assert bridge <= _selected_tags_for_paths([requests])
    assert "vibe-talk" not in groups
    assert "vibe-talk.test.unit" not in _selected_tags_for_paths([requests])
    groups, _b, components, _cb = selection_for([answers])
    assert "vibe-talk" in groups
    assert "vibe-talk.test.unit" in _selected_tags_for_paths([answers])
    assert bridge.isdisjoint(_selected_tags_for_paths([answers]))

    # The sequence that actually closes it. Each producer's source
    # selects the suite holding its freshness check, and the
    # regenerated fixture beside that source brings in the consumer.
    producer = "vibe-talk/src/definition_requests.rs"
    assert "vibe-talk.test.unit" in _selected_tags_for_paths([producer])
    together = _selected_tags_for_paths([producer, requests])
    assert "vibe-talk.test.unit" in together and bridge <= together
    answer_producer = "rs/chat-subscription-slack/tests/rescan.rs"
    assert "rust.chat-subscription.slack" in _selected_tags_for_paths([answer_producer])
    together = _selected_tags_for_paths([answer_producer, answers])
    assert "vibe-talk.test.unit" in together and bridge <= together

    # The README beside the transcript has to keep saying this, since
    # a reader who believes placement runs both sides won't know why
    # a hand edit is unsafe.
    readme = (
        REPO_ROOT / "rs/agentctl/tests/fixtures/definition-request/README.md"
    ).read_text(encoding="utf-8")
    assert "placement" in readme and "alone doesn't do the whole job" in readme
    assert "hand-edited fixture wouldn't run the side that generated" in readme

def test_examples_are_selected_by_their_sources_and_workspace_manifests() -> None:
    example_tags = {"examples.run.python", "examples.run.rust"}

    assert example_tags <= _selected_tags_for_paths(["examples/05-inner-jobs.json"])
    assert example_tags <= _selected_tags_for_paths(["rs/Cargo.lock"])
    assert example_tags.isdisjoint(_selected_tags_for_paths(["py/tick_hub/cli.py"]))


def test_wrkviz_source_selection_reaches_real_browser_gates() -> None:
    browser_tags = {
        "timeline.browser.functional",
        "timeline.browser.benchmark-instrument",
        "timeline.browser.benchmark",
    }

    assert browser_tags <= _selected_tags_for_paths(["py/wrkviz/synthetic.py"])
    assert browser_tags.isdisjoint(_selected_tags_for_paths(["py/tick_hub/cli.py"]))


def test_python_source_selection_reaches_cross_package_cli_surface() -> None:
    selected = _selected_tags_for_paths(["py/tick_hub/cli.py"])

    assert "python.repository-infrastructure.cli-surface" in selected
    assert "python.repository-infrastructure.test" not in selected


def test_tick_hub_python_tests_run_for_both_editions() -> None:
    """#2943 tick-hub-python-suite-in-dag: archived is not ungated.

    The shared tick-hub component selects the complete Python suite for its
    Python source, entrypoint and tests, and for Rust source too.
    """

    for path in (
        "py/tick_hub/cli.py",
        "py/bin/tick-hub",
        "py/tests/test_tickhub_engine.py",
        "rs/tick-hub/src/lib.rs",
    ):
        assert "python.tick-hub.test" in _selected_tags_for_paths([path]), path


def test_planner_python_tests_run_for_both_editions() -> None:
    """#3381 gh-identity: the planner needs tick-hub's pin for its node.

    Nothing shipped noticed the step going missing before this test.
    The shared component test below derives its component steps from
    the graph itself, and `component-planner` still matches the Rust
    and package steps, so deleting `python.planner.test` from the
    fragment left this whole file green while the farm went back to
    building and packaging the Python planner without running any of
    its tests. Naming the step, its command and the paths that select
    it is what stops the next fragment edit from undoing the fix
    quietly. The runner and `conftest.py` stand beside the editions'
    own paths because they reach the step through its
    python-component label rather than its component one.
    """

    step = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()["python.planner.test"]
    assert step.cmd == "python3 scripts/run_component_tests.py --component planner -- -q"
    for path in (
        "py/pr_landing_planner/cli.py",
        "py/bin/pr-landing-planner",
        "py/tests/test_planner_cli.py",
        "rs/pr-landing-planner/src/cli.rs",
        "rs/pr-landing-planner/tests/parser_table.rs",
        "scripts/run_component_tests.py",
        "py/tests/conftest.py",
    ):
        assert "python.planner.test" in _selected_tags_for_paths([path]), path
    assert "python.planner.test" not in _selected_tags_for_paths(["py/tick_hub/cli.py"])


def test_cross_cutting_python_contracts_follow_every_observed_input() -> None:
    by_tag = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    expected_commands = {
        "python.repository-infrastructure.cli-no-optional-deps": (
            "test_cli_smoke_no_optional_deps.py"
        ),
        "python.repository-infrastructure.cli-surface": "test_cli_surface.py",
        "python.repository-infrastructure.cross-environment": (
            "test_cross_env_is_hermetic.py"
        ),
        "python.repository-infrastructure.cross-environment-b": (
            "test_cross_env_is_hermetic.py"
        ),
        "python.repository-infrastructure.cross-environment-c": (
            "test_cross_env_is_hermetic.py"
        ),
        "python.repository-infrastructure.cross-environment-d": (
            "test_cross_env_is_hermetic.py"
        ),
        "python.repository-infrastructure.cross-environment-e": (
            "test_cross_env_is_hermetic.py"
        ),
        "python.repository-infrastructure.cross-environment-f": (
            "test_cross_env_is_hermetic.py"
        ),
        "python.repository-infrastructure.cross-skip-accounting": (
            "test_cross_skip_accounting.py"
        ),
        "python.repository-infrastructure.dispatch-wiring": "test_repo_dispatch_wiring.py",
        "python.repository-infrastructure.package-contract": (
            "test_packaging_infrastructure.py"
        ),
        "python.repository-infrastructure.validation-graph": (
            "test_validation_graph_contract.py"
        ),
    }
    for tag, filename in expected_commands.items():
        assert filename in by_tag[tag].cmd

    python_tool = _selected_tags_for_paths(["py/tick_hub/cli.py"])
    assert {
        "python.repository-infrastructure.cli-no-optional-deps",
        "python.repository-infrastructure.cli-surface",
        "python.repository-infrastructure.dispatch-wiring",
        "python.repository-infrastructure.package-contract",
    } <= python_tool

    assert "python.repository-infrastructure.dispatch-wiring" in _selected_tags_for_paths(
        ["rs/tick-hub/src/lib.rs"]
    )
    assert "python.repository-infrastructure.package-contract" in _selected_tags_for_paths(
        ["py/wrkslots/tests/test_lifecycle.py"]
    )
    assert "python.repository-infrastructure.validation-graph" in _selected_tags_for_paths(
        ["vibe-talk/tests.dag.yaml"]
    )
    cross_harness = _selected_tags_for_paths(["cross/agentctl_differential.py"])
    assert {
        "python.repository-infrastructure.cross-environment",
        "python.repository-infrastructure.cross-environment-b",
        "python.repository-infrastructure.cross-environment-c",
        "python.repository-infrastructure.cross-environment-d",
        "python.repository-infrastructure.cross-environment-e",
        "python.repository-infrastructure.cross-environment-f",
        "python.repository-infrastructure.validation-graph",
    } <= cross_harness
    assert "python.repository-infrastructure.cross-skip-accounting" in _selected_tags_for_paths(
        ["cross/differential.py"]
    )


def test_python_and_rust_package_checkers_select_only_their_artifact_family() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    python_packages = {
        step.tag for step in config.steps if "scripts/check_python_packages.py" in step.cmd
    }
    rust_packages = {
        step.tag for step in config.steps if "scripts/check_rust_packages.py" in step.cmd
    }

    selected_python = _selected_tags_for_paths(["scripts/check_python_packages.py"])
    selected_rust = _selected_tags_for_paths(["scripts/check_rust_packages.py"])
    assert python_packages <= selected_python
    assert rust_packages.isdisjoint(selected_python)
    assert rust_packages <= selected_rust
    assert python_packages.isdisjoint(selected_rust)


def test_shared_pytest_infrastructure_selects_every_actual_consumer() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    component_tests = {
        step.tag
        for step in config.steps
        if "scripts/run_component_tests.py --component" in step.cmd
        or "python3 -m pytest -q tests/" in step.cmd
    }
    sharded_tests = {
        step.tag
        for step in config.steps
        if "scripts/run_pytest_shard.py" in step.cmd and "--self-test" not in step.cmd
    }
    namespace_tests = {
        step.tag for step in config.steps if "scripts/pid_namespace_init.py" in step.cmd
    }

    assert component_tests
    assert sharded_tests
    assert namespace_tests
    assert all(
        "validation-python-component-tests" in step.labels
        for step in config.steps
        if step.tag in component_tests
    )
    assert all(
        "validation-pytest-shards" in step.labels
        for step in config.steps
        if step.tag in sharded_tests
    )
    assert all(
        "validation-python-namespace-tests" in step.labels
        for step in config.steps
        if step.tag in namespace_tests
    )

    assert component_tests <= _selected_tags_for_paths(["py/tests/conftest.py"])
    # Both conftests import the shared load quarantine (#3444), so it
    # reaches the lifecycle shards beside every component test.
    assert component_tests | sharded_tests <= _selected_tags_for_paths(
        ["py/load_quarantine.py"]
    )
    assert sharded_tests <= _selected_tags_for_paths(["scripts/run_pytest_shard.py"])
    assert namespace_tests <= _selected_tags_for_paths(["scripts/pid_namespace_init.py"])


def test_rust_workspace_manifests_select_every_rust_test_without_python_tests() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    rust_tests = {step.tag for step in config.steps if step.tag.startswith("rust.")}
    unrelated_python_suites = {
        step.tag
        for step in config.steps
        if (
            step.tag.startswith("python-lifecycle.")
            or step.tag.startswith("python.")
            and not step.tag.startswith("python.repository-infrastructure.")
        )
    }
    selected = _selected_tags_for_paths(["rs/Cargo.toml"])

    assert rust_tests <= selected
    assert unrelated_python_suites.isdisjoint(selected)


def test_distinct_cli_smokes_live_in_the_canonical_graph() -> None:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    by_tag = config.by_tag()

    expected_commands = {
        "python.experiment-runner.cli-smoke": "plan-round",
        "python.wrkviz.cli-smoke": "wrkviz quickstart",
        "vibe-talk.smoke.cli-help": "--help",
    }
    for tag, command_fragment in expected_commands.items():
        assert command_fragment in by_tag[tag].cmd


# ---- `#362 ci-failure-masking`: one failure must not hide the rest ------------------------------


def _validate_module() -> ModuleType:
    import validate

    return validate


def _allow_any_checkout_shape(monkeypatch: pytest.MonkeyPatch, validate: ModuleType) -> None:
    """Judge validation, not where the gate happened to run (#3140 validate-tests-checkout-shape).

    A gate allowed into a slot root that hosts a nested worktree pops its allowance before the
    steps run, so ``validate.main()`` in a test would otherwise get the #2044
    gate-refuses-slot-root-cwd refusal (rc 2) instead of the fake graph these tests set up;
    ``--list`` already bypasses that check in production, so only the running tests need this.
    The production refusal itself stays pinned against a real nested worktree in
    ``test_gate_admission.py``.
    """
    monkeypatch.setattr(validate.slot_root, "slot_root_problem", lambda *_a, **_k: None)


def test_keep_going_reaches_dagrun_only_when_asked(monkeypatch: pytest.MonkeyPatch) -> None:
    validate = _validate_module()
    commands: list[list[str]] = []

    def capture(command: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        commands.append(list(command))
        return subprocess.CompletedProcess(command, 0)

    for name in ("VALIDATE_DAGRUN_FLAGS", "BOX_FLAGS"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(validate.subprocess, "run", capture)
    assert validate.run(frozenset(), frozenset(), all_contract=True) == 0
    assert validate.run(frozenset(), frozenset(), all_contract=True, keep_going=True) == 0
    eager, keep_going = commands
    assert "--keep-going" not in eager
    assert keep_going.count("--keep-going") == 1
    assert [arg for arg in keep_going if arg != "--keep-going"] == eager


def test_no_result_steps_make_validate_partial_never_ok(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2207: a dagrun NO_RESULT report makes validate PARTIAL (incomplete), exit 3.

    The planted runner writes the no-result report file itself. Both the
    honest exit 3 and a mutant runner that exits 0 over the same report
    must leave validate at PARTIAL with the step named, never OK.
    """
    validate = _validate_module()

    for runner_code in (3, 0):
        def capture(command: list[str], **kw: object) -> subprocess.CompletedProcess[str]:
            env = kw["env"]
            assert isinstance(env, dict)
            Path(env[validate.DAGRUN_NO_RESULT_FILE_ENV]).write_text(
                "g.fail\n", encoding="utf-8"
            )
            return subprocess.CompletedProcess(command, runner_code)

        monkeypatch.setattr(validate.subprocess, "run", capture)
        assert validate.run(frozenset(), frozenset(), all_contract=True) == 3
        out = capsys.readouterr().out
        assert "validate: PARTIAL (incomplete: g.fail)" in out
        assert "validate: OK" not in out


def test_gate_exclusive_phases_run_argv_in_both_positions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1067: phases-given selects by tag in both switch positions.

    Main position (empty exclusive list) must still pass ``--selected``:
    falling back to ``--labels`` would silently skip force-added
    differentials that carry no ``validation-cross`` label. Exclusive
    position must run the exclusive tags afterwards under one
    ``gate.py --exclusive`` admission, serial (``--max-steps 1``).
    """
    validate = _validate_module()
    commands: list[list[str]] = []

    def capture(command: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        commands.append(list(command))
        return subprocess.CompletedProcess(command, 0)

    for name in ("VALIDATE_DAGRUN_FLAGS", "BOX_FLAGS", validate.CROSS_MAIN_PHASE_ENV):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(validate.subprocess, "run", capture)

    main_tags = ["cross.agentctl.differential-0", "cross.plain"]
    assert validate.run(
        frozenset(), frozenset(), all_contract=False,
        gate_exclusive_phases=(main_tags, []),
    ) == 0
    assert len(commands) == 1, "main position is a single dagrun invocation"
    (only,) = commands
    assert only[only.index("--selected") + 1] == ",".join(main_tags)
    assert "--labels" not in only
    assert not any(arg.endswith("gate.py") for arg in only)

    commands.clear()
    exclusive_tags = ["cross.herdr-run.differential"]
    assert validate.run(
        frozenset(), frozenset(), all_contract=False,
        gate_exclusive_phases=(main_tags, exclusive_tags),
    ) == 0
    assert len(commands) == 2, "exclusive position adds one gate.py admission"
    first, second = commands
    assert first[first.index("--selected") + 1] == ",".join(main_tags)
    assert any(arg.endswith("gate.py") for arg in second)
    assert "--exclusive" in second
    assert second[second.index("--selected") + 1] == ",".join(exclusive_tags)
    assert second[second.index("--max-steps") + 1] == "1"


def test_steps_never_inherit_the_hosts_disk_pools(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3485: the gate charges the live pool, and no step ever meets it.

    The main dagrun gets an absent path under validate's own scratch
    whatever the caller set, because the conftests only cover pytest
    sessions and a Rust harness or a shell step would otherwise meet
    the live ledger. No step carries ``gate-exclusive`` today, so the
    phase here is synthetic: it pins that the nested gate process gets
    the caller's exact setting back for its admission, absence
    included, while ``env`` re-scrubs the dagrun that gate admits,
    since gate.py would otherwise hand the live pool straight back to
    those steps.
    """
    validate = _validate_module()
    live = tmp_path / "disk-pools.toml"
    live.write_text("version = 1\n", encoding="utf-8")
    for ambient in (str(live), "", None):
        calls: list[tuple[list[str], dict[str, str], bool, bool]] = []

        def capture(command: list[str], **kw: object) -> subprocess.CompletedProcess[str]:
            env = kw["env"]
            assert isinstance(env, dict)
            named = env.get("DISK_POOLS_CONFIG")
            scratch = Path(named) if isinstance(named, str) and named else None
            calls.append((
                list(command), dict(env),
                scratch is not None and scratch.parent.is_dir(),
                scratch is not None and os.path.lexists(scratch),
            ))
            return subprocess.CompletedProcess(command, 0)

        for name in ("VALIDATE_DAGRUN_FLAGS", "BOX_FLAGS", validate.CROSS_MAIN_PHASE_ENV):
            monkeypatch.delenv(name, raising=False)
        if ambient is None:
            monkeypatch.delenv("DISK_POOLS_CONFIG", raising=False)
        else:
            monkeypatch.setenv("DISK_POOLS_CONFIG", ambient)
        monkeypatch.setattr(validate.subprocess, "run", capture)
        assert validate.run(
            frozenset(), frozenset(), all_contract=False,
            gate_exclusive_phases=(["g.a"], ["x.a"]),
        ) == 0
        assert len(calls) == 2
        (_main, main_env, scratch_stood, pool_stood), (phase, phase_env, _d, _p) = calls
        absent = main_env["DISK_POOLS_CONFIG"]
        assert absent != ambient
        assert Path(absent).is_absolute()
        assert Path(absent).name == "absent-disk-pools.toml"
        assert Path(absent).parent.name.startswith("agent-utils-validate-disk-pools-")
        assert scratch_stood and not pool_stood, "the file must not stand while steps run"
        assert not Path(absent).parent.exists(), "the scratch goes when the run does"
        if ambient is None:
            assert "DISK_POOLS_CONFIG" not in phase_env
        else:
            assert phase_env["DISK_POOLS_CONFIG"] == ambient
        separator = phase.index("--")
        assert phase[separator + 1:separator + 3] == [
            "/usr/bin/env", f"DISK_POOLS_CONFIG={absent}",
        ]
        assert phase[separator + 3].endswith("dagrun")
        assert phase[phase.index("--selected") + 1] == "x.a"


def test_cross_main_phase_env_defaults_to_exclusive(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1067: only ``AGENT_UTILS_CROSS_IN_MAIN_PHASE=1`` leaves the exclusive phase."""
    validate = _validate_module()
    steps: dict[str, dict[str, object]] = {
        "cross.solo": {"labels": [validate.GATE_EXCLUSIVE_LABEL], "deps": []},
        "cross.plain": {"labels": [], "deps": []},
    }
    chosen = {"cross.solo", "cross.plain"}
    monkeypatch.delenv(validate.CROSS_MAIN_PHASE_ENV, raising=False)
    assert validate.partition_gate_exclusive(
        steps, chosen, differentials_enabled=True
    ) == (["cross.plain"], ["cross.solo"])
    monkeypatch.setenv(validate.CROSS_MAIN_PHASE_ENV, "0")
    assert validate.partition_gate_exclusive(
        steps, chosen, differentials_enabled=True
    ) == (["cross.plain"], ["cross.solo"])
    monkeypatch.setenv(validate.CROSS_MAIN_PHASE_ENV, "1")
    assert validate.partition_gate_exclusive(
        steps, chosen, differentials_enabled=True
    ) == (["cross.solo", "cross.plain"], [])


def test_cross_differentials_disabled_by_default() -> None:
    """#1249: without the opt-in, no selection runs a gate-exclusive step."""
    validate = _validate_module()
    steps: dict[str, dict[str, object]] = {
        "cross.solo": {"labels": [validate.GATE_EXCLUSIVE_LABEL], "deps": []},
        "cross.dependent": {"labels": [], "deps": ["cross.solo"]},
        "cross.plain": {"labels": [], "deps": []},
    }
    chosen = {"cross.solo", "cross.dependent", "cross.plain"}
    for kwargs in (
        {},
        {"keep_all": True},
        {"keep_all": True, "exclusive_phase": False},
        {"components": frozenset({"agentctl"}), "keep_all": True},
    ):
        assert validate.partition_gate_exclusive(steps, chosen, **kwargs) == (
            ["cross.plain"],
            [],
        )
    assert validate.partition_gate_exclusive(
        steps, chosen, differentials_enabled=True, exclusive_phase=True
    ) == (["cross.plain"], ["cross.solo", "cross.dependent"])


def test_timing_steps_disabled_by_default() -> None:
    """#1250/#1252: without the opt-in, no selection runs a disabled-optin
    step or its dependent; shared setup it depends on still runs."""
    validate = _validate_module()
    steps: dict[str, dict[str, object]] = {
        "timing.setup": {"labels": [], "deps": []},
        "timing.solo": {
            "labels": [validate.DISABLED_OPTIN_LABEL],
            "deps": ["timing.setup"],
        },
        "timing.dependent": {"labels": [], "deps": ["timing.solo"]},
        "timing.plain": {"labels": [], "deps": ["timing.setup"]},
    }
    chosen = {"timing.setup", "timing.solo", "timing.dependent", "timing.plain"}
    kept, skipped = validate.drop_disabled_optin(steps, chosen)
    assert kept == {"timing.setup", "timing.plain"}
    assert skipped == ["timing.solo"]
    kept, skipped = validate.drop_disabled_optin(
        steps, chosen, include_disabled=True
    )
    assert kept == chosen
    assert skipped == []
    assert validate.include_disabled_steps({validate.INCLUDE_DISABLED_ENV: "1"})
    assert not validate.include_disabled_steps({})
    assert not validate.include_disabled_steps({validate.INCLUDE_DISABLED_ENV: "0"})


def test_all_list_names_skipped_timing_steps_and_optin_plans_them(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1250: `--all --list` names every disabled-optin step as skipped and
    plans none of them; only `--include-disabled` plans them. Steps handled
    by #1248 (fold-latency, keyboard) are planned either way. Since #1251
    (naming #1250) scroll-stability is behaviour-only and planned either
    way too; the timeline benchmarks remain the disabled set."""
    validate = _validate_module()
    monkeypatch.delenv(validate.INCLUDE_DISABLED_ENV, raising=False)
    monkeypatch.setattr(
        validate, "changed_paths", lambda _base: ["vibe-talk/web/index.html"]
    )
    disabled: tuple[str, ...] = ()
    assert validate.main(["--all", "--list"]) == 0
    listed = capsys.readouterr().out
    assert "STEP  vibe-talk.check.scroll-stability-browser" in listed
    assert "timing-sensitive steps disabled by default" in listed
    for tag in disabled:
        assert listed.count(tag) == 1, tag  # named once, as skipped
        assert f"STEP  {tag}" not in listed, tag
    assert "STEP  vibe-talk.check.fold-latency-browser" in listed
    assert "STEP  vibe-talk.check.keyboard-browser" in listed
    assert "STEP  vibe-talk.check.pace-stepper-browser" in listed
    assert "STEP  vibe-talk.check.read-aloud-views-browser" in listed
    assert "STEP  vibe-talk.check.read-aloud-blocks-browser" in listed
    assert "STEP  vibe-talk.check.wit-read-aloud-browser" in listed
    assert "STEP  vibe-talk.check.local-read-aloud-browser" in listed
    assert "STEP  vibe-talk.check.fallback-chain-browser" in listed
    assert "STEP  vibe-talk.check.read-aloud-browser" in listed
    assert validate.main(["--all", "--include-disabled", "--list"]) == 0
    opted = capsys.readouterr().out
    for tag in disabled:
        assert f"STEP  {tag}" in opted, tag


def test_all_cross_filter_keeps_only_components_a_path_selects() -> None:
    """#1190: under --all the gate-exclusive steps are still component-
    filtered by the changed paths, exactly as a path-selected gate does."""
    validate = _validate_module()
    page, _note = validate.cross_filter_for_all(["vibe-talk/web/index.html"])
    assert page is not None and "agentctl" not in page and "herdr-run" not in page
    agentctl, _note = validate.cross_filter_for_all(["py/agentctl/agent.py"])
    assert agentctl is not None and "agentctl" in agentctl and "herdr-run" not in agentctl
    herdr, _note = validate.cross_filter_for_all(["rs/herdr-run/src/main.rs"])
    assert herdr is not None and "herdr-run" in herdr and "agentctl" not in herdr


def test_all_cross_filter_fails_closed() -> None:
    """#1190: an unclassified path or a shared cross trigger keeps all five
    gate-exclusive steps under --all (components None means keep-all)."""
    validate = _validate_module()
    for paths in (
        ["newtop/file.txt"],  # no prefix rule, no owning component
        ["cross/differential.py"],  # the shared differential runner
        ["common/bin/dagrun"],  # shared launcher: every paired tool at once
        ["vibe-talk/web/index.html", "newtop/file.txt"],  # one bad path poisons
    ):
        components, note = validate.cross_filter_for_all(paths)
        assert components is None, (paths, note)
        assert note  # the plan always says why


# --- #3054 validate-selection-precision -------------------------------------
#
# Synthetic locks use real crate names, so component ownership comes from the
# real manifest rather than a second table the test invents. The graph
# assertions name steps that must stand or fall, never a step count: counts
# belong in the issue, where a new DAG fragment can't make them red.


def _lock_package(
    name: str,
    version: str = "0.1.0",
    deps: tuple[str, ...] = (),
    *,
    external: bool = False,
    checksum: str = "a" * 64,
    extra: str = "",
) -> str:
    lines = ["[[package]]", f'name = "{name}"', f'version = "{version}"']
    if external:
        lines += [
            'source = "registry+https://github.com/rust-lang/crates.io-index"',
            f'checksum = "{checksum}"',
        ]
    if deps:
        lines.append("dependencies = [")
        lines += [f' "{dep}",' for dep in deps]
        lines.append("]")
    if extra:
        lines.append(extra)
    return "\n".join(lines) + "\n"


def _lock_base() -> dict[str, str]:
    return {
        "agentctl": _lock_package("agentctl", "0.42.0", ("agent-queue", "serde")),
        "agent-queue": _lock_package("agent-queue"),
        "dagrun": _lock_package("dagrun", deps=("serde",)),
        "farmd": _lock_package("farmd", "0.37.20", ("libc", "serde")),
        "tick-hub": _lock_package("tick-hub", "0.3.5", ("glob", "serde")),
        "glob": _lock_package("glob", "0.3.2", external=True),
        "libc": _lock_package("libc", "0.2.0", external=True),
        "serde": _lock_package("serde", "1.0.0", external=True),
    }


def _lock_text(packages: dict[str, str], version: int = 4) -> str:
    body = "\n".join(packages[name] for name in sorted(packages))
    return ("# This file is automatically @generated by Cargo.\n"
            "# It is not intended for manual editing.\n"
            f"version = {version}\n\n{body}")


def _lock_diff(after: dict[str, str], **kw: int) -> dict[str, FileDiff]:
    validate = _validate_module()
    return {"rs/Cargo.lock": FileDiff(_lock_text(_lock_base()), _lock_text(after, **kw))}


def _selection(
    paths: list[str],
    diffs: dict[str, FileDiff] | None = None,
    lock_text: str | None = None,
) -> tuple[set[str], set[str]]:
    if lock_text is None:
        groups, _because, components, _cb = selection_for(paths, diffs=diffs)
    else:
        groups, _because, components, _cb = selection_for(
            paths, diffs=diffs, lock_text=lock_text)
    return set(groups), set(components)


def _real_lock_bump(crate: str) -> dict[str, FileDiff]:
    """The real lock with only `crate`'s version line moved."""
    text = (REPO_ROOT / "rs/Cargo.lock").read_text(encoding="utf-8")
    lines = text.split("\n")
    at = lines.index(f'name = "{crate}"')
    assert lines[at + 1].startswith('version = "')
    lines[at + 1] = 'version = "999.0.0"'
    return {"rs/Cargo.lock": FileDiff(text, "\n".join(lines))}


BROAD_LOCK = {"hygiene", "rust", "rust-workspace-tests", "cross", "rust-packages"}


def test_a_version_only_lock_selects_the_crates_own_component() -> None:
    """The five ranges behind #3054 each moved one crate's version line."""
    for crate, version, components in (
        ("farmd", "0.38.10", {"farmd"}),
        ("tick-hub", "0.3.6", {"tick-hub"}),
        # agentctl's dependent rides along, exactly as its source would buy.
        ("agentctl", "0.42.1", {"agentctl", "agent-teams"}),
        # A library crate brings its users in this lock too. agentctl is
        # agent-queue's only user here, so the answer matches the manifest;
        # the real-lock test below is where the two maps disagree.
        ("agent-queue", "0.1.1", {"agentctl", "agent-teams"}),
    ):
        after = _lock_base()
        deps = {"farmd": ("libc", "serde"), "tick-hub": ("glob", "serde"),
                "agentctl": ("agent-queue", "serde"), "agent-queue": ()}[crate]
        after[crate] = _lock_package(crate, version, deps)
        assert _selection(["rs/Cargo.lock"], _lock_diff(after)) == (
            {"hygiene", "rust"}, components), crate


def test_a_real_library_version_line_brings_the_users_the_manifest_forgot() -> None:
    """#3054 review: wrkviz depends on agent-harness in the real lock, while
    `rs/agent-harness/` resolves through the manifest to agentctl and
    agent-teams only. A version line travels with the source change that
    earned it, so trusting the manifest here would let an agent-harness
    behaviour change skip wrkviz's tests in the local gate. The lock graph
    is the map that can't drift, and this uses the real one."""
    diffs = _real_lock_bump("agent-harness")
    assert _selection(["rs/Cargo.lock"], diffs) == (
        {"hygiene", "rust"}, {"agentctl", "agent-teams", "wrkviz"})
    # Not just the Rust test workspace clippy would have compiled anyway:
    # wrkviz's Python shards aren't in any other net.
    tags = _tags_for(["rs/Cargo.lock"], diffs)
    assert {"rust.wrkviz.test", "python.wrkviz.shard-0",
            "packages.python.wrkviz"} <= tags


def test_harness_source_brings_wrkviz_even_when_agentctl_takes_the_bump() -> None:
    """#3054 review, the realistic shape this time. `agent-harness` has sat
    at 0.1.0 since it was created, so its behaviour changes never move its
    own lock line: `a96fac3ef6` changed the harness and moved agentctl's
    line alone, and the broad lock rule was the only thing covering wrkviz
    before #3054 narrowed that rule. The source path itself has to ask the
    current lock who uses the crate."""
    paths = ["rs/agent-harness/src/lib.rs", "rs/Cargo.lock", "rs/agentctl/Cargo.toml"]
    diffs = _real_lock_bump("agentctl")  # note whose line moved
    assert _selection(paths, diffs) == (
        {"hygiene", "rust"}, {"agentctl", "agent-teams", "wrkviz"})
    tags = _tags_for(paths, diffs)
    assert {"rust.wrkviz.test", "python.wrkviz.shard-0",
            "packages.python.wrkviz"} <= tags
    # A source-only change was already exposed before #3054, since no lock
    # rode along to mask the gap. It gets the same answer, and the plan says
    # where wrkviz came from.
    _groups, _because, components, component_because = selection_for(paths[:1])
    assert components == {"agentctl", "agent-teams", "wrkviz"}
    assert component_because["wrkviz"].endswith("(current lock graph)")
    # Precision is the other half: adding wrkviz to agentctl's manifest
    # dependents would have fixed the harness by taxing every agentctl lane.
    assert "wrkviz" not in _selection(["rs/agentctl/src/lib.rs"])[1]


def test_every_crates_source_covers_the_owners_of_its_lock_dependents() -> None:
    """#3054 review: the contract that would have caught the drift first.

    This reads the workspace members, the lock and the component manifest
    itself rather than borrowing the selector's parser, because a check
    built from the code it's checking proves nothing. Member directories
    come from `rs/Cargo.toml`, so a crate whose directory stops matching
    its package name fails here by name too, where the selector's own
    `rs/<crate>/` ownership lookup would only go unproved.
    """
    text = (REPO_ROOT / "rs/Cargo.lock").read_text(encoding="utf-8")
    workspace: set[str] = set()
    dependents: dict[str, set[str]] = {}
    for block in text.split("\n[[package]]\n")[1:]:
        lines = block.splitlines()
        name = next(line.split('"', 2)[1] for line in lines
                    if line.startswith('name = "'))
        if not any(line.startswith("source = ") for line in lines):
            workspace.add(name)
        if "dependencies = [" in lines:
            for line in lines[lines.index("dependencies = [") + 1:]:
                if line == "]":
                    break
                dependents.setdefault(line.strip().strip('",').split(" ", 1)[0],
                                      set()).add(name)
    members = _workspace_members()
    assert workspace == set(members)

    manifest: dict[str, object] = json.loads(
        (REPO_ROOT / "validation/components.json").read_text(encoding="utf-8"))

    def owners(crate: str) -> set[str]:
        path = f"rs/{members[crate]}/Cargo.toml"
        found = {component
                 for component in _manifest_parts(manifest, "components")
                 if any(path.startswith(prefix) if prefix.endswith("/")
                        else path == prefix
                        for prefix in _entry_list(manifest, component,
                                                  "source_prefixes"))}
        assert found, crate
        pending = list(found)  # the manifest's own dependents ride along
        while pending:
            for dependent in _entry_list(manifest, pending.pop(),
                                         "reverse_dependencies"):
                if dependent not in found:
                    found.add(dependent)
                    pending.append(dependent)
        return found

    for crate, directory in sorted(members.items()):
        reached, pending = {crate}, [crate]
        while pending:
            for user in dependents.get(pending.pop(), set()):
                if user not in reached:
                    reached.add(user)
                    pending.append(user)
        wanted: set[str] = set()
        for user in reached & workspace:
            wanted |= owners(user)
        source = sorted((REPO_ROOT / "rs" / directory).rglob("*.rs"))[0]
        path = source.relative_to(REPO_ROOT).as_posix()
        groups, components = _selection([path])  # the working tree lock, as main() reads it
        assert groups != set(ALL_GROUPS), (crate, path)  # proved, not flooded
        assert wanted <= components, (crate, path, sorted(wanted - components))


def test_a_current_lock_that_cant_prove_dependents_runs_everything(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3054 review: the manifest's answer is the one shown to be wrong, so
    an unproved current lock can't fall back to it. The broad lock groups
    wouldn't do either — they carry no Python component tests, and
    wrkviz's shards are the hole — so unknown means everything here, the
    same way an unclassified path does."""
    validate = _validate_module()
    harness = ["rs/agent-harness/src/lib.rs"]
    real = (REPO_ROOT / "rs/Cargo.lock").read_text(encoding="utf-8")
    for why, lock_text in (
        ("unreadable TOML", "version = ["),
        ("empty", ""),
        # Parses fine, but it isn't Cargo's generated shape, and the lock
        # parser refuses it whole for the package checker as much as here.
        ("the generated header stripped", real.split("\n", 2)[2]),
        ("CRLF line endings", real.replace("\n", "\r\n")),
    ):
        assert _selection(harness, lock_text=lock_text)[0] == set(ALL_GROUPS), why
    # A deleted lock stays deleted rather than falling back to the file on
    # disk, and a working tree with no lock at all reads the same way.
    deleted = {"rs/Cargo.lock": FileDiff(real, None)}
    assert _selection([*harness, "rs/Cargo.lock"], deleted)[0] == set(ALL_GROUPS)
    monkeypatch.setattr(validate, "REPO_ROOT", tmp_path)
    assert _selection(harness)[0] == set(ALL_GROUPS)
    monkeypatch.undo()

    # A directory under rs/ that the current lock doesn't hold as a crate,
    # whether it's new or the crate just left.
    assert _selection(["rs/something_new/src/lib.rs"])[0] == set(ALL_GROUPS)
    assert _selection(["rs/farmd/src/lib.rs"],
                      lock_text=_lock_text(
                          {k: v for k, v in _lock_base().items() if k != "farmd"}
                      ))[0] == set(ALL_GROUPS)
    # A dependent nobody owns, and a workspace name a registry package
    # shadows: neither closure names components the selector can trust.
    packages = _lock_base()
    packages["mystery"] = _lock_package("mystery", deps=("farmd",))
    assert _selection(["rs/farmd/src/lib.rs"],
                      lock_text=_lock_text(packages))[0] == set(ALL_GROUPS)
    shadowed = (_lock_text(_lock_base()) + "\n"
                + _lock_package("farmd", "9.9.9", external=True))
    assert _selection(["rs/farmd/src/lib.rs"],
                      lock_text=shadowed)[0] == set(ALL_GROUPS)

    # Nothing here taxes a change with no crate source in it, and the
    # launchers under rs/bin/ keep their own rules.
    assert _selection(["py/tick_hub/cli.py"], lock_text="?")[0] != set(ALL_GROUPS)
    assert _selection(["rs/bin/dirsize"], lock_text="?") == (
        {"hygiene", "rust"}, {"dirsize"})


def test_all_cross_filter_judges_the_diffs_it_is_handed() -> None:
    """#3054 review: the `--all` half had no test with diffs passed in, and
    it's the half a later edit could silently unwire. A proved lock is
    narrow, the same lock unproved is a shared trigger, and crate source
    filters on the lock graph's components rather than the manifest's."""
    validate = _validate_module()
    after = _lock_base()
    after["farmd"] = _lock_package("farmd", "0.38.10", ("libc", "serde"))
    diffs = _lock_diff(after)
    proved, note = validate.cross_filter_for_all(["rs/Cargo.lock"], diffs=diffs)
    assert proved == {"farmd"} and "path-filtered" in note
    assert validate.cross_filter_for_all(["rs/Cargo.lock"])[0] is None
    # `_cross_shared_trigger` skips the proved path: a cross-group trigger
    # from another tool's own cross files still filters, while a genuinely
    # shared input beside the same proved lock keeps all five.
    beside, _note = validate.cross_filter_for_all(
        ["rs/Cargo.lock", "cross/dagrun/cli.py"], diffs=diffs)
    assert beside is not None and "farmd" in beside
    assert validate.cross_filter_for_all(
        ["rs/Cargo.lock", "rs/Cargo.toml"], diffs=diffs)[0] is None
    # The harness reaches wrkviz here too, and a current lock that can't
    # prove its dependents keeps everything instead of filtering on the
    # manifest's components.
    harness, _note = validate.cross_filter_for_all(["rs/agent-harness/src/lib.rs"])
    assert harness is not None and "wrkviz" in harness
    assert validate.cross_filter_for_all(
        ["rs/agent-harness/src/lib.rs"], lock_text="?")[0] is None


def test_a_dependency_change_reaches_only_the_crates_that_use_it() -> None:
    after = _lock_base()
    after["serde"] = _lock_package("serde", "1.0.1", external=True, checksum="b" * 64)
    groups, components = _selection(["rs/Cargo.lock"], _lock_diff(after))
    assert groups == {"hygiene", "rust"}
    # Every serde user, with component dependents; wrkslots and vibe-talk
    # aren't in a lock closure they don't stand in.
    assert components == {"agentctl", "agent-teams", "dagrun", "experiment-runner",
                          "farmd", "tick-hub"}

    after = _lock_base()  # a checksum alone is a dependency change too
    after["glob"] = _lock_package("glob", "0.3.2", external=True, checksum="c" * 64)
    assert _selection(["rs/Cargo.lock"], _lock_diff(after)) == ({"hygiene", "rust"}, {"tick-hub"})

    after = _lock_base()  # a crate gaining a dependency
    after["farmd"] = _lock_package("farmd", "0.37.20", ("glob", "libc", "serde"))
    assert _selection(["rs/Cargo.lock"], _lock_diff(after)) == ({"hygiene", "rust"}, {"farmd"})

    after = _lock_base()  # and dropping one, package and all: the old graph speaks
    after["tick-hub"] = _lock_package("tick-hub", "0.3.5", ("serde",))
    del after["glob"]
    assert _selection(["rs/Cargo.lock"], _lock_diff(after)) == ({"hygiene", "rust"}, {"tick-hub"})


def test_an_unproved_lock_keeps_the_broad_rule() -> None:
    validate = _validate_module()
    cases: dict[str, dict[str, FileDiff] | None] = {"no diff at all": None}
    after = _lock_base(); after["wrkslotsd"] = _lock_package("wrkslotsd")
    cases["a workspace member arrives"] = _lock_diff(after)
    after = _lock_base(); del after["farmd"]
    cases["a workspace member leaves"] = _lock_diff(after)
    after = _lock_base(); after["orphan"] = _lock_package("orphan", "1.0.0", external=True)
    cases["a package no crate reaches"] = _lock_diff(after)
    after = _lock_base()
    after["farmd"] = _lock_package("farmd", "0.38.0", ("libc", "serde"), extra='future = true')
    cases["a key this selector doesn't know"] = _lock_diff(after)
    after = _lock_base(); after["farmd"] = _lock_package("farmd", "0.38.0", ("ghost",))
    cases["a dangling dependency"] = _lock_diff(after)
    cases["a new lock format"] = _lock_diff(_lock_base(), version=5)
    base = _lock_text(_lock_base())
    cases["deleted"] = {"rs/Cargo.lock": FileDiff(base, None)}
    cases["added"] = {"rs/Cargo.lock": FileDiff(None, base)}
    cases["unreadable"] = {"rs/Cargo.lock": FileDiff(base, "version = [")}
    cases["the base side unreadable"] = {"rs/Cargo.lock": FileDiff("?", base)}
    for why, diffs in cases.items():
        assert _selection(["rs/Cargo.lock"], diffs) == (BROAD_LOCK, set()), why

    # A crate no component owns proves nothing, even moving only its version.
    before = _lock_base(); before["mystery"] = _lock_package("mystery")
    after = dict(before); after["mystery"] = _lock_package("mystery", "0.2.0")
    diffs = {"rs/Cargo.lock": FileDiff(_lock_text(before), _lock_text(after))}
    assert _selection(["rs/Cargo.lock"], diffs) == (BROAD_LOCK, set())


def test_a_lock_outside_cargos_generated_shape_keeps_the_broad_rule() -> None:
    """#3054 review: `check_rust_packages.py` reads the lock as text, and its
    package nodes aren't in the RUST group — farmd has no package node at
    all. Each text below parses as TOML with the right keys, and most carry
    a farmd version line the selector would otherwise prove narrow."""
    after = _lock_base()
    after["farmd"] = _lock_package("farmd", "0.38.0", ("libc", "serde"))
    bumped = _lock_text(after)
    base = _lock_text(_lock_base())
    packages = _lock_base()
    reordered = (
        "# This file is automatically @generated by Cargo.\n"
        "# It is not intended for manual editing.\nversion = 4\n\n"
        + "\n".join(packages[name] for name in reversed(sorted(packages))))
    cases = {
        "the generated header stripped": bumped.split("\n", 2)[2],
        "the second header line dropped": bumped.replace(
            "# It is not intended for manual editing.\n", "", 1),
        "CRLF line endings": bumped.replace("\n", "\r\n"),
        "a field reformatted": bumped.replace('name = "farmd"', 'name="farmd"', 1),
        "a field single-quoted": bumped.replace(
            'name = "farmd"', "name = 'farmd'", 1),
        "no trailing newline": bumped.rstrip("\n"),
        "a comment Cargo didn't write": bumped + "# hand note\n",
        # Python calls 4.0 equal to 4, so an object comparison saw no change
        # at all; Cargo rejects the file outright.
        "a floating lock version": base.replace("version = 4\n", "version = 4.0\n", 1),
        "a boolean lock version": base.replace("version = 4\n", "version = true\n", 1),
        # Same packages in Cargo's shape, different text. Only identical
        # texts select nothing, because the empty selection carries no build
        # that would read the file.
        "packages reordered": reordered,
    }
    for why, text in cases.items():
        assert text != base, why
        diffs = {"rs/Cargo.lock": FileDiff(base, text)}
        assert _selection(["rs/Cargo.lock"], diffs) == (BROAD_LOCK, set()), why
    # The base side has to stand in the shape too, or the comparison proves
    # nothing about what changed.
    diffs = {"rs/Cargo.lock": FileDiff(bumped.split("\n", 2)[2], bumped)}
    assert _selection(["rs/Cargo.lock"], diffs) == (BROAD_LOCK, set())


def test_a_lock_that_didnt_move_and_the_manifest_beside_it() -> None:
    # Reverted in the working tree: the texts are identical, so nothing runs.
    assert _selection(["rs/Cargo.lock"], _lock_diff(_lock_base())) == ({"hygiene"}, set())
    # rs/Cargo.toml still buys the broad rule. Edition, lints and profiles
    # really can change every crate, whatever the lock beside it proves.
    after = _lock_base(); after["farmd"] = _lock_package("farmd", "0.38.0", ("libc", "serde"))
    groups, components = _selection(["rs/Cargo.toml", "rs/Cargo.lock"], _lock_diff(after))
    assert groups == BROAD_LOCK and components == {"farmd"}


def _manifest_parts(data: dict[str, object], key: str) -> dict[str, object]:
    parts = data[key]
    assert isinstance(parts, dict)
    return parts


def _manifest_entry(data: dict[str, object], name: str) -> dict[str, object]:
    entry = _manifest_parts(data, "components")[name]
    assert isinstance(entry, dict)
    return entry


def _entry_list(data: dict[str, object], name: str, key: str) -> list[str]:
    values = _manifest_entry(data, name)[key]
    assert isinstance(values, list)
    return values


def _manifest_diff(mutate: Callable[[dict[str, object]], object]) -> dict[str, FileDiff]:
    text = (REPO_ROOT / "validation" / "components.json").read_text(encoding="utf-8")
    data: dict[str, object] = json.loads(text)
    mutate(data)
    return {"validation/components.json": FileDiff(text, json.dumps(data, indent=2))}


def test_a_manifest_entry_selects_that_component_and_its_dependents() -> None:
    def register(data: dict[str, object]) -> None:
        _entry_list(data, "tick-hub", "test_files").append("py/tests/test_tickhub_new.py")

    # Hygiene carries the schema and inventory checks, so no group rides
    # along. Repository-infrastructure does, because the graph contract
    # that judges manifests isn't hygiene's.
    assert _selection(["validation/components.json"], _manifest_diff(register)) == (
        {"hygiene"}, {"repository-infrastructure", "tick-hub"})

    def move(data: dict[str, object]) -> None:  # a prefix between two components
        moved = _entry_list(data, "tick-hub", "source_prefixes").pop()
        _entry_list(data, "farmd", "source_prefixes").append(moved)

    assert _selection(["validation/components.json"], _manifest_diff(move))[1] == {
        "farmd", "repository-infrastructure", "tick-hub"}

    def drop_dependent(data: dict[str, object]) -> None:
        _manifest_entry(data, "agentctl")["reverse_dependencies"] = []

    # The dependent the edit removed is the one a new-manifest closure forgets.
    assert _selection(["validation/components.json"], _manifest_diff(drop_dependent))[1] == {
        "agentctl", "agent-teams", "repository-infrastructure"}


def test_a_manifest_reroute_keeps_the_contract_suite_that_judges_it() -> None:
    """#3054 review: removing a prefix outright doesn't escape, since the
    inventory then calls the files unclassified, but moving one does. Both
    entries change, every path stays classified,
    and the hygiene self-test doesn't pin `py/tick_hub/cli.py` — but
    `test_tick_hub_python_tests_run_for_both_editions` in this file does, so
    the graph-contract node has to stand in the plan for a manifest-only
    rerouting."""
    def reroute(data: dict[str, object]) -> None:
        _entry_list(data, "tick-hub", "source_prefixes").remove("py/tick_hub/")
        _entry_list(data, "farmd", "source_prefixes").append("py/tick_hub/")

    diffs = _manifest_diff(reroute)
    assert _selection(["validation/components.json"], diffs) == (
        {"hygiene"}, {"farmd", "repository-infrastructure", "tick-hub"})
    tags = _tags_for(["validation/components.json"], diffs)
    assert {"python.repository-infrastructure.validation-graph",
            "python.tick-hub.test", "rust.farmd.test",
            "repository.hygiene.component-manifest"} <= tags
    assert not [tag for tag in tags if tag.startswith("vibe-talk.")]


def test_a_structural_manifest_change_keeps_the_whole_contract() -> None:
    text = (REPO_ROOT / "validation" / "components.json").read_text(encoding="utf-8")
    mutations: dict[str, Callable[[dict[str, object]], object]] = {
        "a component arrives": lambda d: _manifest_parts(d, "components").update(
            {"new-tool": _manifest_entry(d, "farmd")}),
        "a component leaves": lambda d: _manifest_parts(d, "components").pop("farmd"),
        "a separate file moves": lambda d: _manifest_parts(d, "separate_test_files").update(
            {"py/tests/test_new.py": "some-suite"}),
        "a new schema": lambda d: d.update({"schema_version": 2}),
        "an entry key nobody knows": lambda d: _manifest_entry(d, "farmd").update(
            {"future": []}),
        "a dependent nobody holds": lambda d: _manifest_entry(d, "farmd").update(
            {"reverse_dependencies": ["ghost"]}),
    }
    for why, mutate in mutations.items():
        groups, _components = _selection(
            ["validation/components.json"], _manifest_diff(mutate))
        assert groups == set(ALL_GROUPS), why
    for diff in (FileDiff(text, None), FileDiff(None, text),
                 FileDiff(text, "{"), FileDiff("?", text)):
        groups, _c = _selection(["validation/components.json"],
                                {"validation/components.json": diff})
        assert groups == set(ALL_GROUPS)
    assert _selection(["validation/components.json"],
                      _manifest_diff(lambda d: None)) == ({"hygiene"}, set())


def test_routed_workflows_buy_their_own_lane_and_unknown_ones_buy_everything() -> None:
    for lane in ("farmd-windows", "farmd-static"):
        assert _selection([f".github/workflows/{lane}.yml"]) == (
            {"hygiene", "rust"}, {"farmd", "repository-infrastructure"})
    assert _selection([".github/workflows/vibe-talk.yml"])[0] == {"hygiene", "vibe-talk"}
    assert _selection([".github/workflows/name-drift.yml"])[0] == {"hygiene"}
    for path in (".github/workflows/cross-dagrun.yml", ".github/workflows/nightly-all.yml",
                 ".github/workflows/brand-new.yml", ".github/dependabot.yml",
                 "validation.dag.yaml", "scripts/validate.py",
                 "common/bin/engine-resolver", "rs/bin/cargo-runner"):
        assert _selection([path])[0] == set(ALL_GROUPS), path


def _tags_for(paths: list[str], diffs: dict[str, FileDiff] | None = None) -> set[str]:
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    groups, _b, components, _cb = selection_for(paths, diffs=diffs)
    if set(groups) == set(ALL_GROUPS):
        return {step.tag for step in config.steps}
    labels = [GROUP_LABELS[group] for group in groups]
    labels.extend(f"component-{component}" for component in components)
    return {step.tag for step in _select_steps_by_labels(config, labels).steps}


def test_the_graph_keeps_the_owning_steps_and_drops_the_rest() -> None:
    tags = _tags_for([".github/workflows/farmd-windows.yml"])
    assert {"rust.farmd.test", "repository.check.rust-clippy",
            "repository.hygiene.validation-selector"} <= tags
    assert not [tag for tag in tags if tag.startswith("vibe-talk.")]
    assert "rust.tick-hub.test" not in tags

    after = _lock_base()
    after["serde"] = _lock_package("serde", "1.0.1", external=True, checksum="b" * 64)
    tags = _tags_for(["rs/Cargo.lock"], _lock_diff(after))
    # A component's own cross and package nodes carry its label, so narrowing
    # the groups doesn't lose them.
    assert {"cross.dagrun.differential", "rust-packages.rust.tick-hub",
            "rust.farmd.test", "repository.check.rust-clippy"} <= tags
    assert not [tag for tag in tags if tag.startswith("vibe-talk.")]

    def register(data: dict[str, object]) -> None:
        _entry_list(data, "tick-hub", "test_files").append("py/tests/test_tickhub_new.py")

    tags = _tags_for(["validation/components.json"], _manifest_diff(register))
    assert "rust.tick-hub.test" in tags
    assert "repository.hygiene.component-manifest" in tags
    assert not [tag for tag in tags if tag.startswith("vibe-talk.")]


def test_changed_file_diffs_read_the_base_blob_and_the_working_tree(
    tmp_path: Path,
) -> None:
    validate = _validate_module()
    (tmp_path / "rs").mkdir()
    (tmp_path / "rs" / "Cargo.lock").write_text("before\n", encoding="utf-8")

    def git(*argv: str) -> None:
        done = subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *argv],
            cwd=tmp_path, capture_output=True, text=True, check=False)
        assert done.returncode == 0, done.stderr

    git("init", "-q"); git("add", "rs/Cargo.lock"); git("commit", "-qm", "fixture")
    (tmp_path / "rs" / "Cargo.lock").write_text("after\n", encoding="utf-8")
    paths = ["rs/Cargo.lock", "validation/components.json", "rs/farmd/src/lib.rs"]
    diffs = validate.changed_file_diffs("HEAD", paths, repo_root=tmp_path)
    assert diffs["rs/Cargo.lock"] == FileDiff("before\n", "after\n")
    assert diffs["validation/components.json"] == FileDiff(None, None)
    assert "rs/farmd/src/lib.rs" not in diffs  # only the diff-routed files are read
    assert validate.changed_file_diffs("HEAD", ["rs/farmd/src/lib.rs"],
                                       repo_root=tmp_path) == {}
    unknown = validate.changed_file_diffs("no-such-ref", ["rs/Cargo.lock"],
                                          repo_root=tmp_path)
    assert unknown["rs/Cargo.lock"].before is None  # unproved, so the broad rule

def test_list_judges_the_lock_diff_the_change_actually_holds(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3054: main() has to hand the selector the diffs, or every proved
    selection above stays a library nobody calls and the plan goes broad."""
    validate = _validate_module()
    after = _lock_base()
    after["farmd"] = _lock_package("farmd", "0.38.10", ("libc", "serde"))
    monkeypatch.setattr(validate, "changed_paths", lambda _base: ["rs/Cargo.lock"])
    monkeypatch.setattr(
        validate, "changed_file_diffs", lambda _base, _paths: _lock_diff(after))
    assert validate.main(["--base", "pinned", "--list"]) == 0
    listed = capsys.readouterr().out
    assert "lock diff (version only: farmd)" in listed
    assert "STEP  rust.farmd.test" in listed
    assert "STEP  vibe-talk." not in listed
    assert "STEP  rust.tick-hub.test" not in listed


def test_list_brings_wrkviz_for_harness_source_beside_an_agentctl_bump(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3054 review: main() hands the selector the working tree's lock, so
    the plan itself carries wrkviz's Python shards for the realistic
    range — harness source, agentctl's manifest, agentctl's lock line."""
    validate = _validate_module()
    monkeypatch.setattr(
        validate, "changed_paths",
        lambda _base: ["rs/agent-harness/src/lib.rs", "rs/Cargo.lock",
                       "rs/agentctl/Cargo.toml"])
    monkeypatch.setattr(
        validate, "changed_file_diffs",
        lambda _base, _paths: _real_lock_bump("agentctl"))
    assert validate.main(["--base", "pinned", "--list"]) == 0
    listed = capsys.readouterr().out
    assert "component:wrkviz" in listed and "(current lock graph)" in listed
    assert "STEP  python.wrkviz.shard-0" in listed
    assert "STEP  rust.wrkviz.test" in listed
    assert "STEP  vibe-talk." not in listed


def test_all_list_names_skipped_cross_steps_and_cross_all_forces_them(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1190/#1249: `--all --list` on a page-only change names no
    still-disabled agentctl shard (all five differentials are back in
    the main phase) and plans each of them;
    `--all --cross-all --list` plans them too now that none is disabled;
    `--cross-differentials` remains the explicit opt-in spelling."""
    validate = _validate_module()
    monkeypatch.delenv(validate.CROSS_MAIN_PHASE_ENV, raising=False)
    monkeypatch.setattr(
        validate, "changed_paths", lambda _base: ["vibe-talk/web/index.html"]
    )
    assert validate.main(["--all", "--list"]) == 0
    listed = capsys.readouterr().out
    assert "cross filter (#1190" in listed and "skipped none" in listed
    for tag in (
        "cross.agentctl.herdr-agent-differential",
        "cross.herdr-run.differential",
        "cross.agentctl.differential-0",
        "cross.agentctl.differential-1",
        "cross.agentctl.differential-2",
    ):
        assert f"STEP  {tag}" in listed, tag  # re-enabled in the main phase
    assert validate.main(["--all", "--cross-all", "--list"]) == 0
    forced = capsys.readouterr().out
    # The plan must not call steps disabled that it is about to run (#3241).
    assert "cross differentials disabled by default" not in forced
    assert "STEP  cross.agentctl.differential-0" in forced
    assert "STEP  cross.herdr-run.differential" in forced
    assert validate.main(["--all", "--cross-differentials", "--list"]) == 0
    opted = capsys.readouterr().out
    for tag in (
        "cross.agentctl.differential-0",
        "cross.agentctl.differential-1",
        "cross.agentctl.differential-2",
        "cross.agentctl.herdr-agent-differential",
        "cross.herdr-run.differential",
    ):
        assert f"STEP  {tag}" in opted, tag


def test_a_shared_cross_input_plans_every_differential_through_it(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3241: the five differentials came back to the main phase carrying
    only component labels, so the shared-trigger path that forced in
    `gate-exclusive` steps forced nothing. Editing the runner they all
    execute through, or the workspace manifest, planned none of them."""
    validate = _validate_module()
    differentials = (
        "cross.agentctl.differential-0",
        "cross.agentctl.differential-1",
        "cross.agentctl.differential-2",
        "cross.agentctl.herdr-agent-differential",
        "cross.herdr-run.differential",
    )
    for path in ("cross/differential.py", "rs/Cargo.toml"):
        monkeypatch.setattr(validate, "changed_paths", lambda _base, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _base, _paths: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        listed = capsys.readouterr().out
        for tag in differentials:
            assert f"STEP  {tag}" in listed, (path, tag)
    # One tool's own differential file still buys only that tool's.
    monkeypatch.setattr(
        validate, "changed_paths", lambda _base: ["cross/herdr_differential.py"])
    assert validate.main(["--base", "pinned", "--list"]) == 0
    listed = capsys.readouterr().out
    assert "STEP  cross.herdr-run.differential" in listed
    assert "STEP  cross.agentctl.differential-0" not in listed
    # The bare flags force the same fragment into a selected plan, and the
    # plan must say so rather than calling cross skipped (#3241 review).
    monkeypatch.setattr(validate, "changed_paths", lambda _base: ["README.md"])
    for flag in ("--cross-all", "--cross-differentials"):
        assert validate.main(["--base", "pinned", flag, "--list"]) == 0
        listed = capsys.readouterr().out
        for tag in differentials + ("cross.check.mypy",):
            assert f"STEP  {tag}" in listed, (flag, tag)
        assert f"cross forced by {flag}" in listed, flag


def _git(repo: Path, *argv: str) -> str:
    done = subprocess.run(
        ("git", *argv), cwd=repo, capture_output=True, text=True, check=False,
        env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"},
    )
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def test_a_commit_and_a_range_name_exactly_their_own_change(tmp_path: Path) -> None:
    """#3242: `--base HEAD~1` unions uncommitted work and re-derives a merge
    base, so it can't say what one commit changed. These can."""
    validate = _validate_module()
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    (repo / "a.txt").write_text("a\n")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-qm", "root")
    root = _git(repo, "rev-parse", "HEAD")
    _git(repo, "checkout", "-qb", "feature")
    (repo / "feature.txt").write_text("f\n")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-qm", "feature")
    feature = _git(repo, "rev-parse", "HEAD")
    _git(repo, "checkout", "-q", "main")
    (repo / "main.txt").write_text("m\n")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-qm", "main moves")
    main = _git(repo, "rev-parse", "HEAD")
    # Uncommitted and untracked work must not leak into any of these.
    (repo / "a.txt").write_text("dirty\n")
    (repo / "untracked.txt").write_text("u\n")

    commit = validate.change_range("commit", feature, repo_root=repo)
    assert validate.range_paths(commit, repo_root=repo) == ["feature.txt"]
    root_change = validate.change_range("commit", root, repo_root=repo)
    assert root_change.before is None
    assert validate.range_paths(root_change, repo_root=repo) == ["a.txt"]
    # The pull-request question differs from the net diff once main moved.
    pr = validate.change_range("range", f"{main}...{feature}", repo_root=repo)
    assert pr.before == root
    assert validate.range_paths(pr, repo_root=repo) == ["feature.txt"]
    net = validate.change_range("range", f"{main}..{feature}", repo_root=repo)
    assert validate.range_paths(net, repo_root=repo) == ["feature.txt", "main.txt"]
    with pytest.raises(SystemExit):
        validate.change_range("commit", "no-such-revision", repo_root=repo)
    with pytest.raises(SystemExit):
        validate.change_range("range", "main", repo_root=repo)


def test_commit_json_is_clean_and_uses_that_trees_inputs(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3242: stdout is JSON and nothing else, and the plan doesn't consult
    the working tree. `changed_paths` raising here is the point."""
    validate = _validate_module()

    def refuse(*_args: object, **_kwargs: object) -> list[str]:
        raise AssertionError("a commit plan read the working tree")

    monkeypatch.setattr(validate, "changed_paths", refuse)
    assert validate.main(["commit", "HEAD", "--json"]) == 0
    captured = capsys.readouterr()
    plan = json.loads(captured.out)
    assert plan["change"]["target"]
    assert plan["changed_paths"]
    assert plan["phases"]["main"]
    assert set(plan["needs"]) == {"rs_workspace", "browser", "components"}
    assert plan["mode"] == "commit" and plan["base"] != "origin/main"
    assert all("labels" in step for step in plan["graph"].values())
    assert "with that tree's manifest" in captured.err


def test_running_a_tree_that_is_not_checked_out_refuses(
    capsys: pytest.CaptureFixture[str],
) -> None:
    validate = _validate_module()
    assert validate.main(["commit", "HEAD~1"]) == 2
    assert "refusing to run a tree" in capsys.readouterr().err


def test_a_commit_plan_never_reads_todays_manifest(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3242 review: the cross trigger loaded today's manifest, so a dirty
    tree with a broken components.json crashed the verb meant for it, and
    a lock proved narrow today could suppress another tree's trigger."""
    validate = _validate_module()

    def refuse(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("a commit plan read today's manifest")

    monkeypatch.setattr(validate, "load_manifest", refuse)
    monkeypatch.setattr(validate, "changed_paths", refuse)
    assert validate.main(["commit", "HEAD", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["change"]["target"]


def test_json_beside_evidence_keeps_the_closed_plan_closed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3242 review: gate.py appends an evidence directory to a gated
    `--json` run, so the pair is the case that matters, not each flag."""
    validate = _validate_module()
    evidence = tmp_path / "evidence"
    assert validate.main(
        ["commit", "HEAD", "--json", "--evidence-dir", str(evidence)]) == 0
    stdout = json.loads(capsys.readouterr().out)
    written = json.loads((evidence / "plan.json").read_text())
    assert "needs" in stdout and "change" in stdout
    assert "needs" not in written and "change" not in written
    assert all("labels" not in step for step in written["graph"].values())


def test_the_old_spellings_still_parse_as_aliases() -> None:
    validate = _validate_module()
    assert validate._split_verb(["adv", "--groups", "rust"]) == (None, None, ["--groups", "rust"])
    assert validate._split_verb(["all", "--list"]) == (None, None, ["--all", "--list"])
    assert validate._split_verb(["--base", "x", "--list"]) == (None, None, ["--base", "x", "--list"])
    assert validate._split_verb(["commit", "HEAD", "--json"]) == ("commit", "HEAD", ["--json"])
def test_a_routed_fragment_runs_its_steps_and_their_dependents(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3247: registering one light Rust step planned about 410 steps, 247
    of them vibe-talk. A fragment now runs every step in it, which groups
    alone couldn't say, since some steps carry only component labels."""
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    groups_for = {"rust": {"hygiene", "rust"}, "cross": {"hygiene", "cross"},
                  "examples": {"hygiene", "cross"},
                  "packages": {"hygiene", "python-packages"},
                  "rust-packages": {"hygiene", "rust-packages"},
                  "python": {"hygiene", "python"},
                  "python-lifecycle": {"hygiene", "python"},
                  "timeline": {"hygiene", "timeline-browser"},
                  "repository": {"hygiene", "python", "rust"}}
    for path, namespace in sorted(validate.FRAGMENTS.items()):
        assert set(validate.selection_for([path])[0]) == groups_for[namespace], path
        own = {tag for tag in steps if tag.startswith(f"{namespace}.")}
        assert own, path
        # Dependents transitively, derived here rather than trusted: the
        # repository fragment has 59 direct ones across five namespaces.
        reached = set(own)
        while True:
            added = {tag for tag, step in steps.items() if tag not in reached
                     and set(step.get("deps") or []) & reached}
            if not added:
                break
            reached |= added
        monkeypatch.setattr(validate, "changed_paths", lambda _base, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _base, _paths: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        listed = capsys.readouterr().out
        chosen = {
            line.split()[-1] for line in listed.splitlines() if "  STEP  " in line
        }
        enabled = {
            tag for tag in own
            if "disabled-optin" not in (steps[tag].get("labels") or [])
        }
        assert enabled <= chosen, (path, sorted(enabled - chosen))
        live = {t for t in reached
                if "disabled-optin" not in (steps[t].get("labels") or [])}
        assert live <= chosen, (path, sorted(live - chosen))
        assert not any(tag.startswith("vibe-talk.") for tag in chosen), path
        assert "python.repository-infrastructure.validation-graph" in chosen, path


def test_an_unrouted_fragment_still_buys_everything() -> None:
    """#3247: a new fragment and the registries keep the global rule
    until somebody routes them on purpose."""
    for path in (
        "validation/brand-new.dag.yaml",
        "validation/editions.json",
        "validation/python-tools.txt",
    ):
        assert _selection([path])[0] == set(ALL_GROUPS), path


def test_a_policy_path_names_the_steps_that_invoke_it(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1253: rustfmt planned 285 steps and the no-Any checker 306, because
    their steps share labels with whole suites. The rules name the steps
    themselves now, and this test derives completeness from the graph's
    own commands rather than trusting the table."""
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    commands = {tag: str(step.get("cmd", "")) for tag, step in steps.items()}

    def invokes(cmd: str, needle: str) -> bool:
        """Whether a command runs a policy, asking GNU make itself.

        A parser kept missing shapes make already knows — default
        targets, reopened rules, recursive recipes — so each make
        invocation here becomes a `make -B -n` dry run and the needle
        is looked for in what make says it would do. Direct commands
        match a token pattern, so `cargo +stable fmt` counts too.
        """
        direct = (r"\bcargo\s+(?:[+-]\S+\s+)*fmt\b" if needle == "cargo fmt"
                  else re.escape(needle))
        if re.search(direct, cmd):
            return True
        directory = ""
        for part in re.split(r"&&|;|\||\n", cmd.replace("\\\n", " ")):
            part = part.strip().strip("()")
            try:
                words = shlex.split(part)
            except ValueError:
                words = part.split()
            if words[:1] == ["cd"] and len(words) > 1:
                directory = words[1].strip("./")
                continue
            makers = [i for i, w in enumerate(words)
                      if w.rsplit("/", 1)[-1] in ("make", "$(MAKE)")]
            for i in makers:
                args = words[i + 1:]
                # Make handles -C, -f and the default target itself; the
                # only thing added here is a directory an earlier cd named.
                where = [] if any(a.startswith(("-C", "--directory", "-f", "--file"))
                                  for a in args) or not directory else ["-C", directory]
                done = subprocess.run(
                    ["make", "-B", "-n", "--no-print-directory", *where, *args],
                    cwd=REPO_ROOT, capture_output=True, text=True, timeout=60,
                    env={**os.environ, "MAKEFLAGS": ""})
                # A failed dry run is this test's problem to name, not a
                # quiet "doesn't invoke the policy": a redirection or a
                # trailing comment would otherwise open a silent hole.
                assert done.returncode == 0, (cmd, done.stdout, done.stderr)
                # Dry runs execute recursive-make lines with the shell
                # around them; today's Makefiles pass -n themselves and
                # barely use $(shell), so this stays a read in practice.
                if re.search(direct, done.stdout):
                    return True
        return False

    assert {tag for tag, cmd in commands.items()
            if invokes(cmd, "cargo fmt")} == set(validate.PATH_STEPS["rustfmt.toml"])
    assert {tag for tag, cmd in commands.items()
            if invokes(cmd, "check_no_any")} == set(
        validate.PATH_STEPS["scripts/check_no_any.py"])
    # The shapes a parser missed, checked directly against make.
    for cmd in ("cd vibe-talk && make validate", "cd vibe-talk && make",
                "make -C vibe-talk", "(cd vibe-talk && make validate)",
                "make -Cvibe-talk validate", "make -C vibe-talk/ validate",
                "cd ./vibe-talk && make validate",
):
        assert invokes(cmd, "cargo fmt"), cmd
        assert invokes(cmd, "check_no_any"), cmd
    assert invokes("$(MAKE) check-test-suite-selector mypy", "check_no_any")
    assert invokes("cargo +stable fmt", "cargo fmt")
    assert invokes("make check\ncd vibe-talk && make check", "check_no_any")
    assert not invokes("make -C vibe-talk check", "check_no_any")
    hygiene = {tag for tag, step in steps.items()
               if "validation-hygiene" in (step.get("labels") or [])}
    for path, extra in (("rustfmt.toml", 2), ("scripts/check_no_any.py", 20)):
        monkeypatch.setattr(validate, "changed_paths", lambda _base, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _base, _paths: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        listed = capsys.readouterr().out
        chosen = {line.split()[-1] for line in listed.splitlines()
                  if "  STEP  " in line}
        # Hygiene-relative, so a new hygiene check doesn't break this.
        assert len(chosen - hygiene) == extra, (path, sorted(chosen - hygiene))
        assert set(validate.PATH_STEPS[path]) <= chosen
        assert not any("browser" in tag for tag in chosen), path
        # The header can't call a group skipped beside its steps.
        assert "skip  vibe-talk   " not in listed and "nothing selected" not in listed
    # A renamed step fails closed to the whole graph.
    smaller = {tag: step for tag, step in steps.items()
               if tag != "vibe-talk.check.fmt"}
    assert validate.path_steps(smaller, ["rustfmt.toml"], set()) == set(smaller)


def test_failed_steps_reach_the_records(tmp_path: Path) -> None:
    """#3244: records.json carried no reds, so a nightly couldn't route them."""
    validate = _validate_module()
    path = tmp_path / "failed.json"
    path.write_text(json.dumps(
        [{"tag": "rust.a", "reason": "exit 7"}, {"reason": "no tag"}, "junk"]))
    assert validate._read_failed_steps(path) == [{"tag": "rust.a", "reason": "exit 7"}]
    # Cleared, so phases don't double-count, and None rather than []:
    # a runner that never reported isn't a runner reporting no failures.
    assert validate._read_failed_steps(path) is None
    assert validate._read_failed_steps(tmp_path / "absent.json") is None
    path.write_text("[]")
    assert validate._read_failed_steps(path) == []


def test_runtime_skip_reasons_survive_and_a_malformed_report_does_not(
    tmp_path: Path,
) -> None:
    validate = _validate_module()
    path = tmp_path / "failed.json"
    path.write_text(json.dumps({
        "failed": [], "not_launched": ["g.x"], "aborted": [],
        "runtime_skips": [{"tag": "setup.node22", "reason": "host node too old"}]}))
    assert validate._read_failed_steps(path) == [{
        "tag": "", "not_launched": ["g.x", "setup.node22"],
        "runtime_skips": [{"tag": "setup.node22", "reason": "host node too old"}]}]
    bad_reports: list[dict[str, object]] = [
            {"failed": [], "not_launched": [], "aborted": [],
             "runtime_skips": [{"reason": "no tag"}]},
            {"failed": [{"reason": "no tag"}], "not_launched": [], "aborted": []},
            {"failed": [], "not_launched": [None], "aborted": []},
            {"failed": [], "not_launched": [], "aborted": [], "runtime_skips": {}}]
    for bad in bad_reports:
        path.write_text(json.dumps(bad))
        assert validate._read_failed_steps(path) is None, bad


def test_an_exclusive_phase_that_ran_is_not_reported_unrun(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3244: a failed exclusive step can't sit in both lists, and a phase
    the main failure skipped still names every step it stranded."""
    validate = _validate_module()
    for main_code, exclusive_code, want_failed, want_unrun in (
            (0, 1, ["x.a"], ["x.c"]),
            (1, None, ["g.a"], ["x.a", "x.b", "x.c"])):
        calls: list[list[str]] = []

        def capture(command: list[str], **kw: object) -> subprocess.CompletedProcess[str]:
            calls.append(list(command))
            env = kw["env"]
            assert isinstance(env, dict)
            if any(arg.endswith("gate.py") for arg in command):
                assert exclusive_code is not None, "the phase shouldn't have run"
                Path(env[validate.DAGRUN_FAILED_FILE_ENV]).write_text(json.dumps({
                    "failed": [{"tag": "x.a", "reason": "exit 1"}],
                    "not_launched": ["x.c"], "aborted": [], "runtime_skips": []}))
                return subprocess.CompletedProcess(command, exclusive_code)
            Path(env[validate.DAGRUN_FAILED_FILE_ENV]).write_text(json.dumps({
                "failed": [{"tag": "g.a", "reason": "exit 1"}] if main_code else [],
                "not_launched": [], "aborted": [], "runtime_skips": []}))
            return subprocess.CompletedProcess(command, main_code)

        monkeypatch.setattr(validate.subprocess, "run", capture)
        failed_out: list[object] = []
        assert validate.run(
            frozenset(), frozenset(), all_contract=False,
            gate_exclusive_phases=(["g.a"], ["x.a", "x.b", "x.c"]),
            failed_out=failed_out) == 1
        entries = [x for phase in failed_out if isinstance(phase, list) for x in phase]
        assert [x["tag"] for x in entries if x.get("tag")] == want_failed
        assert sorted({t for x in entries for t in x.get("not_launched", [])}) == want_unrun
        assert len(calls) == (2 if exclusive_code is not None else 1)


def test_a_stranded_pass_prints_partial_and_records_no_local_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """#3244: gate ledgers the printed verdict, so records-only partial
    still read as a pass everywhere a person or the ledger looked."""
    validate = _validate_module()
    _allow_any_checkout_shape(monkeypatch, validate)
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setattr(validate, "selected_cross_nodes", lambda *_a, **_k: [])
    monkeypatch.setattr(validate, "selected_timing_gates", lambda *_a, **_k: [])
    passes: list[object] = []
    monkeypatch.setattr(validate, "record_local_validate_pass",
                        lambda *a, **k: passes.append(a))

    def fake_run(*_args: object, **kw: object) -> int:
        failed_out = kw["failed_out"]
        assert isinstance(failed_out, list)
        failed_out.append([{
            "tag": "", "not_launched": ["g.x", "setup.node22"],
            "runtime_skips": [{"tag": "setup.node22",
                               "reason": "host node too old"}]}])
        return 0

    monkeypatch.setattr(validate, "run", fake_run)
    evidence = tmp_path / "evidence"
    assert validate.main(["--all", "--evidence-dir", str(evidence)]) == 0
    out = capsys.readouterr().out
    assert "validate: OK" not in out
    assert "  setup.node22: never ran (runtime-skip: host node too old)" in out
    assert out.rstrip().endswith(
        "validate: PARTIAL - nothing failed, but 2 selected step(s) never ran "
        "(g.x, setup.node22)")
    records = json.loads((evidence / "records.json").read_text(encoding="utf-8"))
    assert records["verdict"] == "partial"
    assert records["not_launched"] == ["g.x", "setup.node22"]
    assert records["runtime_skips"] == [
        {"tag": "setup.node22", "reason": "host node too old"}]
    assert passes == []


def test_the_keep_going_flag_reaches_the_graph_run(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    validate = _validate_module()
    _allow_any_checkout_shape(monkeypatch, validate)
    seen: list[bool] = []

    def fake_run(*_args: object, keep_going: bool = False, **_kw: object) -> int:
        seen.append(keep_going)
        return 1

    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))  # no host settings file
    monkeypatch.setattr(validate, "run", fake_run)
    assert validate.main(["--all", "--keep-going"]) == 1
    assert validate.main(["--all"]) == 1
    assert seen == [True, False]


# ---- `#2383` scoped host-temp exception: only the wrkslots steps, until #2415 -----------------


def _private_tmp_module() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "_private_tmp_contract", REPO_ROOT / "scripts" / "private_tmp.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_only_the_listed_wrkslots_steps_run_in_the_host_temp_dir() -> None:
    """Liaison 1081's condition 1: `with-private-tmp --host-temp` (a root under /tmp/aut-<uid>)
    is allowed for private_tmp.HOST_TEMP_STEPS only, and every listed step present uses it.
    No step may point a temp base anywhere itself, and no script but the wrapper asks for it."""
    import fnmatch

    private_tmp = _private_tmp_module()
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    allowed = {
        step.tag
        for step in config.steps
        if any(fnmatch.fnmatch(step.tag, pattern) for pattern in private_tmp.HOST_TEMP_STEPS)
    }
    wrapped = {step.tag for step in config.steps if "--host-temp" in step.cmd}
    assert wrapped - allowed == set(), f"not allowed to use the host temp dir: {sorted(wrapped - allowed)}"
    assert allowed - wrapped == set(), f"listed wrkslots steps missing --host-temp: {sorted(allowed - wrapped)}"
    assert len(wrapped) >= 28, (
        "9 lifecycle + 16 wrkslots shards + 2 wrkslots Rust steps + standalone wrkslots"
    )
    for step in config.steps:
        for forbidden in ("/tmp/aut", private_tmp.BASE_ENV, private_tmp.HOST_BASE_ENV):
            assert forbidden not in step.cmd, f"{step.tag} names {forbidden}"
    for path in sorted((REPO_ROOT / "scripts").iterdir()):
        if path.is_file() and path.name not in ("private_tmp.py", "with-private-tmp"):
            text = path.read_text(encoding="utf-8", errors="replace")
            assert "host_temp=" not in text, f"{path.name} asks for a host-temp root"


# ---- `#941 gate-pytest-basetemp-leak`: each run owns its pytest temp root ----------------------


def test_each_run_owns_a_pytest_temp_root_and_removes_it_read_only_parts_too(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    validate = _validate_module()
    _allow_any_checkout_shape(monkeypatch, validate)
    temp = tmp_path / "temp"
    temp.mkdir()
    monkeypatch.setattr(validate.tempfile, "tempdir", str(temp))
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))  # no host settings file
    # The #941 root is what a run uses when it is opted out of the #2383 private run root (and
    # not handed one by an outer gate, as this test is when the gate runs it); the private-root
    # path has its own tests in test_private_tmp.py.
    monkeypatch.setenv("AGENT_UTILS_PRIVATE_TMP", "0")
    monkeypatch.delenv("AGENT_UTILS_RUN_TMP", raising=False)
    roots: list[Path] = []

    def fake_run(*_args: object, pytest_root: Path | None = None, **_kw: object) -> int:
        assert pytest_root is not None and pytest_root.is_dir()
        assert pytest_root.parent == temp
        assert pytest_root.name.startswith(f"{validate.PYTEST_ROOT_PREFIX}{os.getpid()}-")
        # What a permissions test leaves in its basetemp: a directory nobody may enter.
        locked = pytest_root / "pytest-of-user" / "pytest-0" / "test_x0" / "locked"
        locked.mkdir(parents=True)
        (locked / "file").write_text("x", encoding="utf-8")
        locked.chmod(0)
        roots.append(pytest_root)
        return 1

    monkeypatch.setattr(validate, "run", fake_run)
    assert validate.main(["--all"]) == 1
    assert validate.main(["--all"]) == 1
    first, second = roots
    assert first != second, "concurrent or successive runs never share a root"
    assert not first.exists() and not second.exists()
    assert list(temp.iterdir()) == []


def test_the_graph_runs_with_the_pytest_temp_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    validate = _validate_module()
    environments: list[dict[str, str]] = []

    def capture(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        env = kwargs.get("env")
        assert isinstance(env, dict)
        environments.append(env)
        return subprocess.CompletedProcess(command, 0)

    monkeypatch.setattr(validate.subprocess, "run", capture)
    assert validate.run(frozenset(), frozenset(), all_contract=True, pytest_root=tmp_path) == 0
    assert environments[0][validate.PYTEST_TEMPROOT_ENV] == str(tmp_path)


def test_a_stale_root_of_a_dead_run_is_swept_and_live_or_fresh_ones_kept(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    validate = _validate_module()
    monkeypatch.setattr(validate.tempfile, "tempdir", str(tmp_path))
    old = time.time() - validate.STALE_PYTEST_ROOT_SECONDS - 60
    dead = tmp_path / f"{validate.PYTEST_ROOT_PREFIX}999999999-abc"
    live = tmp_path / f"{validate.PYTEST_ROOT_PREFIX}{os.getpid()}-abc"
    fresh = tmp_path / f"{validate.PYTEST_ROOT_PREFIX}999999998-abc"
    for root in (dead, live, fresh):
        (root / "pytest-of-user").mkdir(parents=True)
    for root in (dead, live):
        os.utime(root, (old, old))
    assert validate.sweep_stale_pytest_roots() == [dead]
    assert not dead.exists() and live.exists() and fresh.exists()


def _workflow(name: str) -> dict[str, object]:
    import yaml

    class NoDuplicates(yaml.SafeLoader):
        # YAML keeps the last duplicate key and says nothing, which once
        # dropped the nightly's BOX_FLAGS when STEPS got its own env block.
        def construct_mapping(self, node: yaml.MappingNode, deep: bool = False) -> dict[object, object]:
            keys = [self.construct_object(key, deep=True) for key, _ in node.value]
            assert len(keys) == len(set(keys)), f"{name}: duplicate key in {keys}"
            return super().construct_mapping(node, deep=deep)

    text = (REPO_ROOT / ".github" / "workflows" / name).read_text(encoding="utf-8")
    loaded = yaml.load(text, Loader=NoDuplicates)  # noqa: S506 - SafeLoader subclass
    assert isinstance(loaded, dict)
    return loaded


def _job(workflow: dict[str, object], name: str) -> dict[str, object]:
    jobs = workflow["jobs"]
    assert isinstance(jobs, dict)
    job = jobs[name]
    assert isinstance(job, dict)
    return job


def _steps(job: dict[str, object]) -> list[dict[str, object]]:
    steps = job["steps"]
    assert isinstance(steps, list) and all(isinstance(step, dict) for step in steps)
    return steps


def _runs(job: dict[str, object]) -> list[str]:
    return [str(step.get("run", "")) for step in _steps(job)]


def test_ci_runs_the_whole_graph_past_a_failure() -> None:
    validate_job = _job(_workflow("cross-dagrun.yml"), "validate")
    assert 'python3 scripts/validate.py --base "$BASE" --steps "$STEPS" --keep-going' in \
        _runs(validate_job)
    nightly = _job(_workflow("nightly-all.yml"), "contract")
    assert any(run.startswith('python3 scripts/validate.py --steps "$STEPS" --keep-going')
               for run in _runs(nightly))


def test_hosted_validation_checks_out_the_pinned_issue_reader_and_pins_mypy() -> None:
    """#3241: hygiene builds the pinned `mb` from `ext/minibeads`, and a
    hosted runner has no sibling clone to recover it from, so a checkout
    without submodules failed both issue-parse steps on every hosted run
    — including a push that changed only issue files. Mypy floated the
    same way: the hosted install took a release that reports errors in
    untouched files where the version lanes gate with is clean."""
    # Sameness is the point (#3251): both jobs read the one constraints
    # file, so there isn't a one-sided bump left to make.
    assert "mypy==" in (REPO_ROOT / "validation/python-tools.txt").read_text()
    for name, job_name in (("cross-dagrun.yml", "validate"),
                           ("nightly-all.yml", "contract")):
        job = _job(_workflow(name), job_name)
        checkouts = [step for step in _steps(job)
                     if str(step.get("uses", "")).startswith("actions/checkout@")]
        assert checkouts, name
        for step in checkouts:
            options = step.get("with")
            assert isinstance(options, dict) and options.get("submodules") is True, name
        installs = [run for run in _runs(job) if "pip install" in run and "mypy" in run]
        assert installs and all(
            "-c validation/python-tools.txt" in run for run in installs), name


def test_the_farmd_target_lanes_see_pull_requests() -> None:
    """#3241: Windows and musl breakage was found after landing because
    both focused lanes triggered on push only. A pull request tests its
    own commits, on the same paths the push lane uses."""
    for name in ("farmd-windows.yml", "farmd-static.yml"):
        workflow = _workflow(name)
        # YAML 1.1 reads the bare key `on` as True, so find it by shape.
        triggers = next(
            value for key, value in workflow.items()
            if key == "on" or not isinstance(key, str))
        assert isinstance(triggers, dict), name
        assert triggers["pull_request"]["paths"] == triggers["push"]["paths"], name


def test_the_nightly_matrix_covers_the_whole_contract(capsys: pytest.CaptureFixture[str]) -> None:
    """#3244: the plan job generates namespaces from validate's own plan,
    so a new step can't be forgotten and named work runs once."""
    workflow = _workflow("nightly-all.yml")
    contract, plan = _job(workflow, "contract"), _job(workflow, "plan")
    assert contract["needs"] == "plan"
    assert contract["strategy"]["fail-fast"] is False  # type: ignore[index]
    shard = contract["strategy"]["matrix"]["shard"]  # type: ignore[index]
    assert shard == "${{ fromJSON(needs.plan.outputs.matrix) }}"
    assert contract["timeout-minutes"] == 90
    runs = " ".join(_runs(plan))
    assert "validate.py --all --cross-all --json" in runs and "nightly_partition.py" in runs
    validate = _validate_module()
    # The real plan, manifest and cross filter included: a hand-built one
    # let an unsorted manifest crash the plan job while this test passed.
    assert validate.main(["--all", "--cross-all", "--json"]) == 0
    real = json.loads(capsys.readouterr().out)
    whole = set(real["phases"]["main"]) | set(real["phases"]["gate_exclusive"])
    spec = importlib.util.spec_from_file_location(
        "nightly_partition", SCRIPTS / "nightly_partition.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    shards = module.partition(real)
    named = [set(s["steps"].split(",")) for s in shards]
    assert set().union(*named) == whole
    assert sum(len(x) for x in named) == len(whole)
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    planned = [validate._close_over_deps(steps, set(x)) & whole for x in named]
    # Every shard through the real planner, so the closure above isn't
    # the only witness and no shard resurrects disabled work.
    finals = []
    for row, expect in zip(shards, planned, strict=True):
        assert validate.main(["--steps", row["steps"], "--json"]) == 0
        shard = json.loads(capsys.readouterr().out)
        final = set(shard["phases"]["main"]) | set(shard["phases"]["gate_exclusive"])
        assert final == expect, row["name"]
        # Validate's own needs for that shard, not the partitioner's word.
        assert row["browser"] == str(shard["needs"]["browser"]).lower(), row["name"]
        # The same for the runner's user-namespace setup (#3460): the shard's own plan decides
        # whether any step it runs carries the label, not the partitioner's word.
        wants = any(module.USER_NAMESPACE_LABEL in shard["graph"][tag]["labels"] for tag in final)
        assert row["userns"] == str(wants).lower(), row["name"]
        pins = any(module.USER_CPUSET_LABEL in shard["graph"][tag]["labels"] for tag in final)
        assert row["cpuset"] == str(pins).lower(), row["name"]
        finals.append(final)
    assert set().union(*finals) == whole
    # Chromium and its libraries are the expensive setup; most shards skip it.
    assert sum(s["browser"] == "true" for s in shards) < len(shards)
    # The user-namespace setup is wanted by the shards that run a namespace step, and only those.
    assert 0 < sum(s["userns"] == "true" for s in shards) < len(shards)
    # The shards that hold the wrkslotsd library tests (`rust`, `repository`), the standalone
    # check (`packages`) and the namespace shards (`python`, `python-lifecycle`) all ask.
    by_name = {s["name"]: s["userns"] for s in shards}
    for name in ("rust", "repository", "packages", "python", "python-lifecycle"):
        assert by_name[name] == "true", (name, by_name)
    # The hard CPU pin's setup belongs to the one shard with the live-scope step, in both lanes.
    assert [s["name"] for s in shards if s["cpuset"] == "true"] == ["cross"]
    for job in (contract, _job(_workflow("cross-dagrun.yml"), "validate")):
        assert [s.get("if") for s in _steps(job) if "ci_runner_cpuset.py" in str(s.get("run"))] == [
            "matrix.shard.cpuset == 'true'"]
    conditions = {s.get("name"): s.get("if") for s in _steps(contract)}
    assert conditions["allow unprivileged user namespaces for the steps that need them"] == \
        "matrix.shard.userns == 'true'"
    assert conditions["Chromium only for a shard that opens one"] == \
        "matrix.shard.browser == 'true'"
    assert conditions["keep the benchmark measurements"] == \
        "always() && matrix.shard.browser == 'true'"
    assert not any("npm ci --prefix" in run for run in _runs(contract))
    # Why no workflow install is needed: the graph step every contract
    # consumer depends on brings the pinned tools itself.
    assert "provision-node-packages vibe-talk/contract" in \
        str(steps["vibe-talk.setup.contract-tools"]["cmd"])
    for consumer in ("vibe-talk.check.contract", "vibe-talk.build.release",
                     "vibe-talk.build.page", "vibe-talk.check.clippy"):
        assert "vibe-talk.setup.contract-tools" in steps[consumer]["deps"], consumer
    malformed = json.loads(json.dumps(real))
    malformed["graph"]["rust.farmd.test"]["resources"]["browser"] = "1"
    unlabelled = json.loads(json.dumps(real))
    unlabelled["graph"]["rust.farmd.test"]["labels"] = "needs-user-namespace"
    unreadable = json.loads(json.dumps(real))
    del unreadable["graph"]["python.wrkslots.shard-0"]["labels"]
    for wrong in ({**real, "mode": "groups"},
                  {**real, "options": {**real["options"], "cross_all": False}},
                  {**real, "phases": {**real["phases"], "extra_phase": ["rust.x"]}},
                  {**real, "phases": {"main": "rust.x", "gate_exclusive": []}},
                  {**real, "phases": {"main": ["rust.x", "rust.x"], "gate_exclusive": []}},
                  {**real, "phases": {"main": [], "gate_exclusive": []}},
                  {**real, "options": {**real["options"], "include_disabled": True}},
                  {**real, "graph": {}}, malformed, unlabelled, unreadable):
        with pytest.raises(SystemExit):
            module.partition(wrong)
    # Exact flags only, because gate.py sniffs this command.
    with pytest.raises(SystemExit):
        validate.main(["--st", "rust.farmd.test", "--list"])


def _partitioner() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "nightly_partition", SCRIPTS / "nightly_partition.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_a_change_runs_as_shards_that_drop_no_step(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """#700: as one job the contract of a push was cut off at 90 minutes."""
    validate, module = _validate_module(), _partitioner()
    assert validate.main(["--all", "--json"]) == 0
    real = json.loads(capsys.readouterr().out)
    whole = set(real["phases"]["main"]) | set(real["phases"]["gate_exclusive"])
    parent = subprocess.run(["git", "rev-parse", "HEAD~1"], cwd=REPO_ROOT, check=True,
                            capture_output=True, text=True).stdout.strip()
    # What a push plan carries: its own mode, and the commit before it.
    pushed = {**real, "mode": "range", "base": parent}
    out = module.partition_change(pushed)
    assert set(out) == {"validate_base", "validate_shards"} and out["validate_base"] == parent
    shards = json.loads(out["validate_shards"])
    named = [step for shard in shards for step in shard["steps"].split(",")]
    assert len(named) == len(set(named)) and set(named) == whole
    # Each shard through the real planner: it takes the base beside the steps and keeps them all.
    for shard in shards:
        assert validate.main(["--base", parent, "--steps", shard["steps"], "--json"]) == 0
        plan = json.loads(capsys.readouterr().out)
        final = set(plan["phases"]["main"]) | set(plan["phases"]["gate_exclusive"])
        assert plan["base"] == parent and set(shard["steps"].split(",")) <= final <= whole
        assert shard["browser"] == str(plan["needs"]["browser"]).lower(), shard["name"]
    # The workflow reads the lines this prints.
    path = tmp_path / "plan.json"
    path.write_text(json.dumps(pushed))
    assert module.main(["--change", str(path)]) == 0
    assert capsys.readouterr().out == "".join(f"{key}={value}\n" for key, value in out.items())
    # A plan --steps couldn't repeat refuses, rather than leaving something out.
    for wrong in ({**pushed, "mode": "steps"}, {**pushed, "base": None}, {**pushed, "base": ""},
                  {**pushed, "options": {**real["options"], "include_disabled": True}},
                  {**pushed, "options": {**real["options"], "cross_differentials": True}},
                  {**pushed, "phases": {"main": real["phases"]["main"][1:],
                                        "gate_exclusive": real["phases"]["main"][:1]}},
                  {**pushed, "graph": {}}):
        with pytest.raises(SystemExit):
            module.partition_change(wrong)


def test_no_workflow_takes_whatever_rust_is_newest() -> None:
    """#700: Rust 1.101 brought stricter lints, and clippy went red overnight on untouched code.
    One version for every current-toolchain job, raised on purpose; 1.85.0 is the declared floor."""
    used = {
        str(step["uses"]).partition("@")[2]
        for path in sorted((REPO_ROOT / ".github/workflows").glob("*.yml"))
        for job in _workflow(path.name)["jobs"].values()  # type: ignore[attr-defined]
        for step in job.get("steps", [])
        if str(step.get("uses", "")).startswith("dtolnay/rust-toolchain@")
    }
    assert "1.85.0" in used and len(used) == 2, used
    assert all(re.fullmatch(r"1\.\d+\.\d+", version) for version in used), used


def test_the_nightly_records_coldness_before_any_cache_fills() -> None:
    """#3244: the receipt existed and nothing called it, so a night
    couldn't prove how it started and kept no records to route."""
    contract = _job(_workflow("nightly-all.yml"), "contract")
    steps = _steps(contract)
    names = [str(step.get("name", "")) for step in steps]
    receipt = names.index("record whether this shard starts cold")
    # After the pinned tooling can print its versions, before cargo,
    # Chromium or the graph provisions anything into a build cache.
    assert names.index("install the tooling the contract runs on") < receipt
    for later in ("fetch locked Rust dependencies",
                  "Chromium only for a shard that opens one",
                  "the entire portable current-toolchain contract"):
        assert receipt < names.index(later), later
    run = str(steps[receipt]["run"])
    for cache in ("rs/target", "vibe-talk/target", ".dagrun",
                  "vibe-talk/contract/node_modules",
                  "py/tests/js/browser/node_modules",
                  "ext/minibeads/target", ".mypy_cache", "py/.mypy_cache",
                  '"${XDG_CACHE_HOME:-$HOME/.cache}/agent-utils/node"',
                  "~/.cache/ms-playwright",
                  "~/.cargo/registry", "~/.cargo/git", "~/.npm"):
        assert f"--cache {cache}" in run, cache
    assert "if" not in steps[receipt]  # every shard, not browser ones alone
    # The receipt leaves before the long contract can time out, while
    # the evidence upload survives an ordinary red shard.
    keep = {str(step.get("name")): step for step in steps}
    assert names.index("keep the cold receipt") == receipt + 1
    assert keep["keep the cold receipt"]["with"]["if-no-files-found"] == "error"  # type: ignore[index]
    assert keep["keep the shard evidence"].get("if") == "always()"
    validate_run = str(keep["the entire portable current-toolchain contract"]["run"])
    assert '--evidence-dir "$RUNNER_TEMP/nightly/evidence"' in validate_run
    # No pull-request cache may ever reach this run.
    workflow = _workflow("nightly-all.yml")
    jobs = workflow["jobs"]
    assert isinstance(jobs, dict)
    # setup-python's cache: pip restores one just as surely.
    for job in jobs.values():
        if not isinstance(job, dict):
            continue
        for step in _steps(job):
            options = step.get("with")
            assert "actions/cache" not in str(step.get("uses", ""))
            assert not (isinstance(options, dict) and "cache" in options), step
    # Capture shouldn't prevent or overturn the measurement.
    for name in ("record whether this shard starts cold", "keep the cold receipt",
                 "keep the shard evidence"):
        assert keep[name].get("continue-on-error") is True, name


def test_the_nightly_notifier_survives_a_job_timeout() -> None:
    workflow = _workflow("nightly-all.yml")
    contract = _job(workflow, "contract")
    notify = _job(workflow, "notify")
    # Plan too: its failure skips every shard, so contract alone would
    # leave the emptiest night silent.
    assert notify["needs"] == ["plan", "contract"]
    assert notify["permissions"] == {
        "actions": "read",
        "contents": "read",
        "issues": "write",
    }
    condition = " ".join(str(notify["if"]).split())
    assert condition == (
        "always() && github.event_name == 'schedule' && "
        "(needs.plan.result == 'failure' || needs.plan.result == 'cancelled' || "
        "needs.contract.result == 'failure' || needs.contract.result == 'cancelled')"
    )
    assert "matrix.name" not in str(contract)
    [run_step] = [s for s in _steps(contract) if "--steps" in str(s.get("run", ""))]
    env = run_step["env"]
    assert isinstance(env, dict)
    assert set(env) == {"BOX_FLAGS", "AGENT_UTILS_CROSS_ALLOW_SKIP", "STEPS"}
    assert not any("github-script" in str(step.get("uses", "")) for step in _steps(contract))
    [step] = _steps(notify)
    script = str(step["with"]["script"])  # type: ignore[index]
    assert "labels: 'nightly'" in script
    assert "open[0].number" in script
    assert "timed out after" in script
    assert "was cancelled after" in script
    assert "never ran, because the plan job" in script


def test_the_rust_suites_run_past_a_failing_test_binary() -> None:
    by_tag = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    unit = by_tag["vibe-talk.test.unit"].cmd
    assert "cargo test" in unit and "--no-fail-fast" in shlex.split(unit)
    rust_tests = [step for tag, step in by_tag.items() if tag.startswith("rust.")
                  and "cargo test" in step.cmd]
    assert rust_tests
    assert all("--no-fail-fast" in shlex.split(step.cmd) for step in rust_tests)


def test_the_app_page_suite_runs_once_beside_the_rust_suites() -> None:
    # `#472 gate-flake-hardening`: the page suite's harness is skipped by the unit step, and the suite
    # is run by steps of its own, so neither pays for it twice and neither loses it.
    # `test-time-vibe-talk`: those steps are interleaved slices, straight through node; together they
    # are the whole suite only if every slice of one count is some step's, once.
    by_tag = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    unit = shlex.split(by_tag["vibe-talk.test.unit"].cmd)
    harness = (REPO_ROOT / "vibe-talk/tests/voice_page.rs").read_text(encoding="utf-8")
    assert "fn the_voice_page_suite_passes()" in harness
    # Skipped by its exact name: libtest's --skip is otherwise a substring, and would skip any test
    # whose name contained it in every binary, run by no step at all.
    assert unit[unit.index("--skip") + 1] == "the_voice_page_suite_passes" and "--exact" in unit
    assert "vibe-talk.build.tests" in by_tag["vibe-talk.test.unit"].deps
    slices: list[str] = []
    for tag, step in by_tag.items():
        tokens = shlex.split(step.cmd)
        if not any(token.endswith("tests/js/voice_page.test.mjs") for token in tokens):
            continue
        shard = [token.split("=", 1)[1] for token in tokens if token.startswith("VOICE_PAGE_SHARD=")]
        assert len(shard) == 1, f"{tag} runs the page suite without naming exactly one slice"
        slices.append(shard[0])
        # Nothing built: the slices are node over the checked-out page, beside the builds. The
        # allowed deps are provisioning only: the Node 22 step (#865), because the slices run node
        # itself, and the contract tools, because the page build inside a slice needs the pinned
        # esbuild. They wait for the pinned toolchain, never for a build.
        assert set(step.deps) <= {"vibe-talk.setup.node22", "vibe-talk.setup.contract-tools"}, (
            f"{tag} waits on {step.deps}"
        )
        assert tag not in by_tag["vibe-talk.test.unit"].deps
    assert slices, "no step runs the page suite"
    count = len(slices)
    assert sorted(slices) == sorted(f"{index}/{count}" for index in range(count)), slices


def _declared_parts(script: Path) -> list[str] | None:
    """The names in a browser check's module-level `PARTS` literal, or None if it has none."""
    for node in ast.parse(script.read_text(encoding="utf-8")).body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target, value = node.targets[0], node.value
        elif isinstance(node, ast.AnnAssign) and node.value is not None:
            target, value = node.target, node.value
        else:
            continue
        if isinstance(target, ast.Name) and target.id == "PARTS":
            return list(ast.literal_eval(value))
    return None


def _parts_named(tokens: list[str]) -> list[str]:
    named = [token.split("=", 1)[1] for token in tokens if token.startswith("--part=")]
    return named + [tokens[at + 1] for at, token in enumerate(tokens[:-1]) if token == "--part"]


def test_a_browser_check_split_into_parts_runs_every_part_once() -> None:
    # `#474 browser-lane-critical-path`: a long browser check is split into parts the gate runs
    # side by side. Together the parts are the whole check only if every part is some step's, once,
    # and no step still runs the whole (which would pay for it twice). One part per step keeps each
    # step's name, budget and failure about one part.
    by_tag = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    split: dict[str, list[str]] = {}
    for script in sorted((REPO_ROOT / "vibe-talk/tests").glob("*.py")):
        parts = _declared_parts(script)
        if parts is not None:
            split[script.name] = parts
    assert "approval_card_browser.py" in split
    for name, parts in split.items():
        target = name.removesuffix(".py").replace("_", "-")
        runs = [tokens for tokens in (shlex.split(step.cmd) for step in by_tag.values())
                if any(Path(token).name == name for token in tokens)]
        assert runs, f"no step runs {name}"
        assert not [step.tag for step in by_tag.values() if target in shlex.split(step.cmd)], \
            f"a step runs all of {name} through its make target"
        stepped: list[str] = []
        for tokens in runs:
            named = _parts_named(tokens)
            assert len(named) == 1, f"a step runs {name} with parts {named}, not exactly one"
            stepped += named
        assert sorted(stepped) == sorted(parts), f"{name}: steps run parts {stepped}, it declares {parts}"


def test_the_timeline_redraw_budget_holds_every_browser_slot() -> None:
    # `#474 browser-lane-critical-path`: the browser cap went from 1 to 4 (and to 8 on 2026-11-07). The redraw budget is a
    # timing, so it still runs with no other browser step beside it, whatever the cap is.
    cfg = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    benchmark = cfg.by_tag()["timeline.browser.benchmark"]
    assert benchmark.hint.resources["browser"] == cfg.resource_caps["browser"]


def test_the_fold_latency_budget_holds_every_browser_slot() -> None:
    cfg = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    benchmark = cfg.by_tag()["vibe-talk.check.fold-latency-browser"]
    assert benchmark.hint.resources["browser"] == cfg.resource_caps["browser"]
    assert "--report-only" not in benchmark.cmd
    assert "--budget-ms" not in benchmark.cmd


# ---- `#361 python-minimum-timeout` --------------------------------------------------------------

PY310_SHARDS = 28


def test_the_minimum_python_tests_run_as_shards_that_each_report() -> None:
    workflow = _workflow("cross-dagrun.yml")
    # A workflow edit runs the complete graph, which keeps going past a failure: as long red as
    # green, and close to the old 60 minutes.
    assert _job(workflow, "validate")["timeout-minutes"] == 90
    short = _job(workflow, "python-minimum")
    assert "make check-python-packages" in _runs(short)
    assert not any("-m pytest" in run or "run_pytest_shard" in run for run in _runs(short))

    tests = _job(workflow, "python-minimum-tests")
    strategy = tests["strategy"]
    assert isinstance(strategy, dict)
    assert strategy["fail-fast"] is False
    assert strategy["matrix"] == {"shard": list(range(PY310_SHARDS))}
    steps = _steps(tests)
    [pytest_step] = [step for step in steps if "run_pytest_shard.py" in str(step.get("run", ""))]
    command = str(pytest_step["run"])
    assert f"--shard ${{{{ matrix.shard }}}}/{PY310_SHARDS} " in command
    assert "-p run_component_tests" in command  # names a failure the moment it happens
    assert "set -o pipefail" in command and pytest_step["shell"] == "bash"
    # A slow shard is stopped by its step's own limit, so the steps after it still report.
    step_limit, job_limit = pytest_step["timeout-minutes"], tests["timeout-minutes"]
    assert isinstance(step_limit, int) and isinstance(job_limit, int)
    assert (step_limit, job_limit) == (22, 30)
    assert "if" not in pytest_step and "continue-on-error" not in pytest_step
    later = steps[steps.index(pytest_step) + 1:]
    assert later and all(step.get("if") == "${{ !cancelled() }}" for step in later)


def _shard_summary_program() -> str:
    tests = _job(_workflow("cross-dagrun.yml"), "python-minimum-tests")
    [run] = [run for run in _runs(tests) if "GITHUB_STEP_SUMMARY" in run]
    lines = run.splitlines()
    start = next(index for index, line in enumerate(lines) if line.endswith("<<'EOF'"))
    end = max(index for index, line in enumerate(lines) if line == "EOF")
    return "\n".join(lines[start + 1:end]) + "\n"


def _summarize(tmp_path: Path, report: Path, log: Path) -> str:
    program = tmp_path / "summary.py"
    program.write_text(_shard_summary_program(), encoding="utf-8")
    done = subprocess.run(
        [sys.executable, str(program), str(report), str(log)],
        env={**os.environ, "SHARD": "3"}, capture_output=True, text=True, check=False,
    )
    assert done.returncode == 0, done.stderr
    return done.stdout


def test_a_shard_summary_names_its_failures_from_the_report_or_else_the_log(
    tmp_path: Path,
) -> None:
    report, log = tmp_path / "shard.xml", tmp_path / "shard.log"
    assert "shard 3: 0 failed (no report and no log" in _summarize(tmp_path, report, log)

    log.write_text(
        "....F\ncomponent-tests: FAILED tests/test_a.py::test_one (call)\n"
        "component-tests: FAILED tests/test_a.py::test_one (call)\n.",
        encoding="utf-8",
    )
    stopped = _summarize(tmp_path, report, log)
    assert "shard 3: 1 failed (log only" in stopped
    assert "- `tests/test_a.py::test_one (call)`" in stopped

    report.write_text(
        '<?xml version="1.0"?><testsuites><testsuite>'
        '<testcase classname="tests.test_b" name="test_two"><properties>'
        '<property name="nodeid" value="tests/test_b.py::test_two[x]"/></properties>'
        '<failure message="boom"/></testcase>'
        '<testcase classname="tests.test_b" name="test_three"><error message="e"/></testcase>'
        '<testcase classname="tests.test_b" name="test_fine"/>'
        "</testsuite></testsuites>",
        encoding="utf-8",
    )
    finished = _summarize(tmp_path, report, log)
    assert "shard 3: 2 failed (JUnit report)" in finished
    assert "- `tests/test_b.py::test_two[x]`" in finished
    assert "- `tests.test_b::test_three`" in finished
    assert "test_fine" not in finished

    # A shard killed mid-write leaves a truncated report; the log still names its failures.
    report.write_text('<testsuites><testsuite><testcase classname="tests.test_b"', encoding="utf-8")
    truncated = _summarize(tmp_path, report, log)
    assert "shard 3: 1 failed (log only" in truncated
    assert "- `tests/test_a.py::test_one (call)`" in truncated


# ---- `#365 package-step-cpu-budget` -------------------------------------------------------------


def test_every_package_build_declares_a_cpu_budget_above_the_small_step_default() -> None:
    from dagrun.model import DEFAULT_SMALL_CPU_TIMEOUT

    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    packages = [step for step in config.steps if step.tag.startswith("packages.python.")]
    # Archived Python editions stay registered AND packaged (Scheme A archive):
    # tick-hub and pr-landing-planner keep their package builds.
    assert len(packages) == 11  # plus Python-only agent-scratch
    for step in packages:
        assert step.cpu_timeout > DEFAULT_SMALL_CPU_TIMEOUT, step.tag


def test_per_component_selection_is_narrow() -> None:
    """#1253: a sample change for one component selects that component's
    steps and no step owned by an unrelated component."""

    agentctl = _selected_tags_for_paths(["py/agentctl/agent.py"])
    assert any(tag.startswith("python.agentctl") for tag in agentctl)
    assert not any(tag.startswith("python.wrkslots") for tag in agentctl)

    wrkslots = _selected_tags_for_paths(["py/wrkslots/cli.py"])
    assert any(tag.startswith("python.wrkslots") for tag in wrkslots)
    assert not any(tag.startswith("python.agentctl") for tag in wrkslots)

    timeline = _selected_tags_for_paths(["py/tests/js/browser/fixture-server.cjs"])
    assert "timeline.browser.functional" in timeline
    assert not any(tag.startswith("vibe-talk.") for tag in timeline)

    page = _selected_tags_for_paths(["vibe-talk/web/index.html"])
    assert any(tag.startswith("vibe-talk.") for tag in page)
    assert "timeline.browser.functional" not in page


def _build_out_dirs(cmd: str) -> list[str]:
    """Output directories a step's command builds a page into."""
    tokens = shlex.split(cmd)
    return [tokens[i + 1] for i, token in enumerate(tokens[:-1])
            if token == "--out" and "build.mjs" in " ".join(tokens[max(0, i - 3):i + 1])]


def test_no_two_concurrent_steps_write_the_same_output_directory() -> None:
    """#2117: build.mjs replaces its whole output directory, so two
    steps that can run at the same time must never write the same
    one (a reader of the shared target/web died ENOENT mid-rebuild).
    Writers of one directory must be ordered by dependency."""
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    by_tag = {step.tag: step for step in config.steps}

    def ordered_before(a: str, b: str) -> bool:
        seen: set[str] = set()
        stack = list(by_tag[a].deps)
        while stack:
            dep = stack.pop()
            if dep == b:
                return True
            if dep not in seen and dep in by_tag:
                seen.add(dep)
                stack.extend(by_tag[dep].deps)
        return False

    writers: dict[str, list[str]] = {}
    for step in config.steps:
        for out in _build_out_dirs(step.cmd):
            writers.setdefault(out, []).append(step.tag)
    for out, tags in writers.items():
        for i, a in enumerate(tags):
            for b in tags[i + 1:]:
                assert ordered_before(a, b) or ordered_before(b, a), (
                    f"{a} and {b} both write {out} and neither depends on the other")


def test_quote_dismiss_serves_its_own_page_build() -> None:
    """#2117: quote-dismiss no longer reads the shared target/web."""
    config = dag_from_path(REPO_ROOT / "validation.dag.yaml")
    step = next(s for s in config.steps if s.tag == "vibe-talk.check.quote-dismiss-browser")
    assert "target/web-quote-dismiss" in step.cmd
    assert "VIBE_TALK_WEB_ROOT=$PWD/target/web " not in step.cmd


def test_the_evidence_plan_matches_the_printed_plan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3143: --list --evidence-dir writes the selection as JSON, and its
    phases are exactly the STEP lines the human plan prints."""
    validate = _validate_module()
    paths = ["py/dagrun/scheduler.py", "vibe-talk/web/index.html"]
    monkeypatch.setattr(validate, "changed_paths", lambda _base: paths)
    monkeypatch.delenv(validate.INCLUDE_DISABLED_ENV, raising=False)
    monkeypatch.delenv(validate.CROSS_MAIN_PHASE_ENV, raising=False)
    evidence = tmp_path / "evidence"
    assert validate.main(
        ["--base", "pinned", "--keep-going", "--list", "--evidence-dir", str(evidence)]
    ) == 0
    listed = capsys.readouterr().out
    plan = json.loads((evidence / "plan.json").read_text(encoding="utf-8"))
    assert not (evidence / "records.json").exists()
    assert plan["schema"] == validate.EVIDENCE_PLAN_SCHEMA
    assert plan["mode"] == "path" and plan["base"] == "pinned"
    assert plan["changed_paths"] == paths and plan["all_contract"] is False
    assert plan["options"]["keep_going"] is True
    assert plan["options"]["groups"] is None
    groups = {group["name"]: group for group in plan["groups"]}
    assert [group["name"] for group in plan["groups"]] == list(validate.GROUPS)
    assert groups["python"]["state"] == "run"
    assert groups["python"]["because"] == "py/dagrun/scheduler.py"
    assert groups["rust"]["state"] == "narrow" and groups["rust"]["because"] is None
    assert {c["name"]: c["because"] for c in plan["components"]} == {
        "dagrun": "py/dagrun/scheduler.py",
        "experiment-runner": "reverse dependency of dagrun",
    }
    stepped = [line.split()[1] for line in listed.splitlines()
               if line.strip().startswith("STEP ")]
    assert sorted(plan["phases"]["main"] + plan["phases"]["gate_exclusive"]) == sorted(stepped)
    assert set(plan["expected_cross_nodes"]) <= set(stepped)
    assert set(plan["expected_timing_gates"]) <= set(stepped)
    dropped = {entry["step"]: entry["reason"] for entry in plan["dropped_steps"]}
    assert dropped["vibe-talk.check.scroll-soak-browser"] == "disabled-optin"
    assert not set(dropped) & set(stepped)


def test_dropped_steps_name_every_reason_in_graph_order() -> None:
    """#3143: the cascade gets its own reason, and a labelled cross step
    says whether the disable or the component filter dropped it."""
    validate = _validate_module()
    steps: dict[str, dict[str, object]] = {
        "a.disabled": {"labels": [validate.DISABLED_OPTIN_LABEL], "deps": []},
        "b.dependent": {"labels": [], "deps": ["a.disabled"]},
        "c.solo": {"labels": [validate.GATE_EXCLUSIVE_LABEL], "deps": []},
        "d.dependent": {"labels": [], "deps": ["c.solo"]},
        "e.plain": {"labels": [], "deps": []},
    }
    chosen = set(steps)
    for enabled, solo_reason in ((False, "cross-differentials-disabled"),
                                 (True, "cross-filtered")):
        assert validate._dropped_steps(
            steps,
            before_disabled=chosen,
            disabled_labelled=["a.disabled"],
            after_disabled={"c.solo", "d.dependent", "e.plain"},
            before_partition={"c.solo", "d.dependent", "e.plain"},
            final={"e.plain"},
            differentials_enabled=enabled,
        ) == [
            {"step": "a.disabled", "reason": "disabled-optin"},
            {"step": "b.dependent", "reason": "dependent-of-disabled-step"},
            {"step": "c.solo", "reason": solo_reason},
            {"step": "d.dependent", "reason": "dependent-of-dropped-cross-step"},
        ]


def test_an_evidence_directory_must_be_new_and_outside_the_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3143: records inside the checkout would move the tree, and a reused
    directory would mix two runs."""
    validate = _validate_module()
    monkeypatch.setattr(validate, "changed_paths", lambda _base: [])
    assert validate.main(
        ["--list", "--evidence-dir", str(REPO_ROOT / "evidence")]) == 2
    assert not (REPO_ROOT / "evidence").exists()
    used = tmp_path / "used"
    used.mkdir()
    (used / "plan.json").write_text("{}", encoding="utf-8")
    assert validate.main(["--list", "--evidence-dir", str(used)]) == 2


def test_the_handover_keeps_raw_records_on_partial_and_failed_runs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3143: the runners' own files survive the run, and records.json
    says what was expected, what went missing, and what each file hashes
    to. A failed graph gets the same handover as a partial one."""
    validate = _validate_module()
    monkeypatch.setattr(validate, "host_env", lambda _environ: {})
    monkeypatch.setattr(
        validate, "selected_cross_nodes",
        lambda *_a, **_k: ["cross.x", "cross.missing"])
    monkeypatch.setattr(
        validate, "selected_timing_gates", lambda *_a, **_k: ["gate.x"])
    codes = iter([0, 7])

    def fake_run(*_args: object, **kw: object) -> int:
        coverage, timings = kw["coverage_dir"], kw["timing_dir"]
        assert isinstance(coverage, Path) and isinstance(timings, Path)
        (coverage / "x.json").write_text(json.dumps({
            "tool": "x", "node": "cross.x", "verdict": "PARTIAL", "checks": 1,
            "skipped": [{"label": "profile", "kind": "boxing"}],
        }), encoding="utf-8")
        (coverage / "link.txt").symlink_to(coverage / "x.json")
        timings_module = validate.case_timings
        timings_module.write_records(
            timings, runner="pytest", gate="gate.x", inventory=["t::one"],
            cases=[timings_module.CaseRecord("pytest", "gate.x", "t::one", "pass", 0.25)],
        )
        return next(codes)

    monkeypatch.setattr(validate, "run", fake_run)
    results = []
    for name in ("partial", "failed"):
        evidence = tmp_path / name
        results.append((evidence, validate.main(
            ["--groups", "hygiene", "--evidence-dir", str(evidence)])))
    assert [code for _evidence, code in results] == [0, 7]
    for (evidence, _code), verdict, dag_code in zip(
            results, ("partial", "failed"), (0, 7), strict=True):
        plan = json.loads((evidence / "plan.json").read_text(encoding="utf-8"))
        records = json.loads((evidence / "records.json").read_text(encoding="utf-8"))
        assert plan["mode"] == "groups" and plan["changed_paths"] is None
        assert plan["expected_cross_nodes"] == ["cross.x", "cross.missing"]
        assert records["schema"] == validate.EVIDENCE_RECORDS_SCHEMA
        assert records["verdict"] == verdict and records["dag_exit_code"] == dag_code
        assert records["cross_coverage"]["missing_nodes"] == ["cross.missing"]
        assert records["cross_coverage"]["skipped_by_kind"] == {"boxing": 1}
        assert records["case_timings"]["missing_gates"] == []
        files = {entry["path"]: entry for entry in records["files"]}
        raw = (evidence / "cross-coverage" / "x.json").read_bytes()
        assert files["cross-coverage/x.json"] == {
            "path": "cross-coverage/x.json", "bytes": len(raw),
            "sha256": hashlib.sha256(raw).hexdigest(),
        }
        assert files["cross-coverage/link.txt"] == {
            "path": "cross-coverage/link.txt", "symlink": True}
        assert any(path.startswith("case-timings/") for path in files)


def test_visible_cargo_tests_carry_a_cmdtype() -> None:
    """#3243: cmdtype is what lets CI fail closed on a wrapper, so a
    visible rs/ cargo test without one is a structural gap, not a
    tokenizer problem."""
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    for tag, step in steps.items():
        if tag.startswith("vibe-talk."):
            continue
        packages, unnamed = validate._cargo_test_packages(tag, str(step.get("cmd", "")))
        if packages or unnamed:
            assert step.get("cmdtype") in ("cargo-test", "cargo-nextest"), tag


def test_every_cargo_step_runs_locked() -> None:
    """#3246: a gate mustn't rewrite Cargo.lock, or a clean checkout
    proves a different dependency graph than the one that lands.
    `cargo fmt` isn't in the rule, because it neither rewrites a stale
    lock nor creates a missing one — and it rejects --locked outright,
    which shadow caught after I'd read the wrong --help. The one
    deliberate exception builds an extracted archive against a copied
    lock and verifies the subset before its locked re-run."""
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    # Fail closed: every subcommand needs --locked unless it's named
    # here, so update, vendor or a plugin can't walk in unguarded.
    # Only what provably never resolves. Deny and audit aren't here:
    # one exposes --locked precisely so it won't rewrite a stale lock,
    # and the other can rewrite the manifest outright.
    exempt = {"fmt", "clean", "help", "search", "version"}

    def unlocked_in(tokens: list[str]) -> list[str]:
        """The subcommands in one token stream that resolve unlocked."""
        separators = {"&&", "||", ";", "|", "&", "(", ")"}
        found = []
        for i, token in enumerate(tokens):
            if token.rsplit("/", 1)[-1] not in ("cargo", "cargo-nextest", "$CARGO"):
                continue
            rest = []
            for word in tokens[i + 1:]:
                if word in separators:
                    break
                rest.append(word)
            # No credit for a global --locked: cargo swallows it before
            # dispatching to a plugin, so `cargo --locked deny check`
            # resolves freely. The flag belongs after the subcommand,
            # where whoever runs can actually see it.
            while rest and rest[0].startswith(("+", "-")):
                rest = rest[2:] if rest[0] in (
                    "--color", "--config", "-Z", "-C") else rest[1:]
            if token.rsplit("/", 1)[-1] == "cargo-nextest":
                subcommand = "nextest"
            elif rest:
                subcommand, rest = rest[0], rest[1:]
            else:
                continue
            if subcommand in exempt:
                continue
            if subcommand == "metadata" and "--no-deps" in rest:
                continue
            before = rest[:rest.index("--")] if "--" in rest else rest
            if "--locked" not in before and "--frozen" not in before:
                found.append(subcommand)
        return found

    def check_command(where: str, cmd: str) -> None:
        # Comments per original line, before flattening: afterwards a #
        # would swallow every following command, and without it a
        # comment mentioning cargo would read as work.
        tokens: list[str] = []
        for line in cmd.replace("\\\n", " ").splitlines():
            spaced = re.sub(r"(&&|\|\||[;|&()])", r" \1 ", line)
            try:
                tokens.extend(shlex.split(spaced, comments=True))
            except ValueError:
                tokens.extend(spaced.split())
            tokens.append(";")
        assert not unlocked_in(tokens), (where, cmd)

    for tag, step in steps.items():
        check_command(tag, str(step.get("cmd", "")))
    for path in [REPO_ROOT / "Makefile", REPO_ROOT / "vibe-talk/Makefile",
                 *sorted((REPO_ROOT / "vibe-talk/tests/dag.d").glob("*.mk"))]:
        for line in path.read_text().replace("\\\n", " ").splitlines():
            if line.startswith("\t"):
                check_command(str(path), line.strip())
    assert "run_cargo build --quiet --locked" in \
        (REPO_ROOT / "rs/bin/cargo-runner").read_text()
    # Scripts by their syntax tree, through the same checker: a substring
    # check would let a second unlocked call sail through.
    unlocked: list[tuple[str, str]] = []
    for path in sorted((REPO_ROOT / "scripts").glob("*.py")):
        for node in ast.walk(ast.parse(path.read_text())):
            if not isinstance(node, ast.List) or not node.elts:
                continue
            words = [e.value if isinstance(e, ast.Constant) else "$X"
                     for e in node.elts]
            if words[0] != "cargo" and not (
                    isinstance(node.elts[0], ast.Call)
                    and "CARGO" in ast.unparse(node.elts[0])):
                continue
            words[0] = "cargo"
            unlocked.extend((path.name, sub) for sub in unlocked_in(
                [str(w) for w in words]))
    assert unlocked == [("check_rust_packages.py", "build")], unlocked
    # The holes a resolving-set guard left, checked directly.
    for cmd in ("cargo doc --no-deps", "cargo clippy --no-deps", "cargo update",
                "cargo -q test", "cargo test -- --locked", "cargo vendor",
                "cargo deny check", "cargo audit fix", "cargo --locked deny check",
                "cargo --frozen audit fix", "cargo --locked nextest run",
                "cargo --locked test"):
        assert unlocked_in(shlex.split(cmd)), cmd
    with pytest.raises(AssertionError):
        check_command("probe", "echo hi # note\ncargo test")
    check_command("probe", "cargo test --locked # cargo build is slower")
    for cmd in ("cargo metadata --no-deps", "cargo fmt --all", "cargo --version",
                "cargo test --locked", "cargo test --frozen",
                "cargo --color always test --locked", "cargo -C rs fmt --all",
                "cargo deny check --locked"):
        assert not unlocked_in(shlex.split(cmd)), cmd


def test_python_tooling_is_pinned_in_one_place() -> None:
    """#3251: workflows named versions inline, twice, while the rest
    floated. One constraints file answers for CI and a local run, and
    every package a lane requests has to be in it — a constraints flag
    beside an unpinned ruff wouldn't prove anything."""
    def normalise(name: str) -> str:
        return re.sub(r"[-_.]+", "-", name).lower()

    pins: dict[str, str] = {}
    for line in (REPO_ROOT / "validation/python-tools.txt").read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            # Exact and unmarked: a glob or an impossible marker would
            # let the package float while reading as pinned.
            match = re.fullmatch(
                r"([A-Za-z0-9][A-Za-z0-9_.-]*)==([0-9][0-9A-Za-z.!+_-]*)", line)
            assert match and "*" not in line, line
            assert normalise(match.group(1)) not in pins, line
            pins[normalise(match.group(1))] = match.group(2)
    assert set(pins) == {
        "mypy", "playwright", "pytest", "pyyaml", "setuptools", "types-pyyaml",
        "websockets", "exceptiongroup", "greenlet", "iniconfig",
        "mypy-extensions", "packaging", "pathspec", "pluggy", "pyee",
        "pygments", "tomli", "typing-extensions"}
    def check_run(where: str, run: str, directory: object = None) -> int:
        """Installs in one run block, refusing every other spelling."""
        found = 0
        for part in re.split(r"&&|;|\||\n", run.replace("\\\n", " ")):
            try:
                words = shlex.split(part, comments=True)
            except ValueError:
                words = part.split()
            if not any(re.fullmatch(
                    r"pip[0-9.]*(\.exe)?|pipx|uv|uvx|-mpip|pip\.__main__",
                    w.rsplit("/", 1)[-1]) for w in words):
                continue
            if words in (["python", "-m", "pip", "--version"],
                         ["python3", "-m", "pip", "--version"],
                         ["uv", "--version"]):
                continue
            # One canonical shape, or pip3.12 and uv would hide a
            # seventh install from the count below.
            assert words[:4] in (["python", "-m", "pip", "install"],
                                 ["python3", "-m", "pip", "install"]), (where, part)
            assert directory in (None, ".", ""), (where, directory)
            found += 1
            args = words[4:]
            requested, skip, constraints = [], False, 0
            for word in args:
                if skip:
                    skip = False
                    assert word == "validation/python-tools.txt", (where, part)
                elif word in ("-c", "--constraint"):
                    skip = True
                    constraints += 1
                elif word in ("--upgrade", "-U"):
                    continue
                elif word.startswith("-"):
                    raise AssertionError(f"{where}: unknown pip option {word}")
                else:
                    requested.append(word)
            assert constraints == 1 and not skip, (where, part)
            for package in requested:
                assert re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", package), package
                assert normalise(package) in pins, (where, package)
        return found

    installs = 0
    import yaml

    def runs_in(node: object) -> list[tuple[str, object]]:
        if isinstance(node, dict):
            here = [(str(node["run"]), node.get("working-directory"))] \
                if "run" in node else []
            return here + [x for value in node.values() for x in runs_in(value)]
        if isinstance(node, list):
            return [x for value in node for x in runs_in(value)]
        return []

    for path in sorted((REPO_ROOT / ".github").rglob("*.yml")) + \
            sorted((REPO_ROOT / ".github").rglob("*.yaml")):
        text = path.read_text()
        assert not re.search(r"(?m)^\s*PIP_[A-Z_]+\s*:", text), path
        assert "PIP_CONSTRAINT=" not in text and "PIP_REQUIREMENT=" not in text
        for run, directory in runs_in(yaml.safe_load(text)):
            installs += check_run(str(path), run, directory)
    assert installs == 7, installs
    for bad in ("python -mpip install ruff", "uvx mypy .",
                "Scripts/pip.exe install ruff", "pip3.12 install ruff",
                "python -m pip install -c validation/python-tools.txt ruff",
                "python -m pip install -c validation/python-tools.txt -c other.txt pytest",
                "PIP_CONSTRAINT=other.txt python -m pip install pytest"):
        with pytest.raises(AssertionError):
            check_run("probe", bad)
    assert check_run("probe", "python -m pip --version") == 0
    assert "python3 -m pip install -c validation/python-tools.txt" in \
        (REPO_ROOT / "setup").read_text()


def test_a_crate_doesnt_run_wrkslots_debug_tests(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1253: validation-rust put wrkslotsd's debug lib tests in every
    crate's plan. Its component and workspace-tests labels select it for wrkslots and for a workspace profile change."""
    validate = _validate_module()
    for path, want in (("rs/farmd/src/lib.rs", False),
                       ("rs/tick-hub/src/lib.rs", False),
                       ("rs/wrkslotsd/src/lib.rs", True),
                       ("rs/Cargo.toml", True), ("rs/Cargo.lock", True)):
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        assert ("repository.check.wrkslots-debug-test" in chosen) is want, path
        assert "repository.check.rust-clippy" in chosen, path


def test_a_registry_runs_its_checker_not_everything(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3247: known-red and signal-targets each have a checker that
    judges them whole, so editing one shouldn't cost 409 steps."""
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    if sys.version_info >= (3, 11):
        import tomllib
    else:
        import tomli as tomllib
    known = tomllib.loads((REPO_ROOT / "validation/known-red.toml").read_text())
    assert known.get("version") == 2
    assert set(known) <= {"version", "known-red"}, sorted(known)
    for entry in known.get("known-red", []):
        assert entry["step"] in steps, entry
    hygiene = {tag for tag, step in steps.items()
               if "validation-hygiene" in (step.get("labels") or [])}
    for path in ("validation/known-red.toml", "validation/signal-targets.toml"):
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        # Hygiene-relative, like the PATH_STEPS count above, because
        # hygiene is always-on and grows on purpose: #3101's wiki-schema
        # has to run on every change (ai_docs/ selects nothing else, and
        # a page may cite a path anywhere, so a rename elsewhere can
        # break it), and an absolute count would red this registry test
        # for every check added that way. What #3247 narrowed is the
        # rest, so that stays pinned exactly.
        assert hygiene <= chosen, (path, sorted(hygiene - chosen))
        assert len(chosen - hygiene) == 13, (path, sorted(chosen - hygiene))
        assert all(tag.startswith("python.repository-infrastructure.")
                   for tag in chosen - hygiene), path
        assert "repository.hygiene.signal-targets" in chosen
        assert "repository.hygiene.wiki-schema" in chosen
        assert "python.repository-infrastructure.test" in chosen
        assert "python.repository-infrastructure.validation-graph" in chosen
        assert not any(tag.startswith("vibe-talk.") for tag in chosen)


def test_steps_mode_covers_a_partition_once(
    capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, everything = validate.selected_graph(
        frozenset(), frozenset(), all_contract=True)
    everything, _ = validate.drop_disabled_optin(steps, everything)
    namespaces = sorted({tag.split(".")[0] for tag in everything})
    planned: list[set[str]] = []
    for name in namespaces:
        wanted = sorted(tag for tag in everything if tag.split(".")[0] == name)
        assert validate.main(["--steps", ",".join(wanted), "--list"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        # Exactly the named work plus its dependencies, whatever the
        # contract's size happens to be that month.
        assert chosen == validate._close_over_deps(steps, set(wanted)) & everything, name
        planned.append(chosen)
    assert set().union(*planned) == everything
    # Artifact producers close too, not only deps.
    assert validate._close_over_deps(
        {"a": {"deps": [], "artifact_deps": [{"step": "b", "artifact": "x"}]},
         "b": {"deps": ["c"]}, "c": {}}, {"a"}) == {"a", "b", "c"}
    with pytest.raises(SystemExit):
        validate.main(["--steps", "no.such.step", "--list"])


def test_a_launcher_link_runs_its_tool_not_everything(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1253: common/bin/ made a symlink global, so repointing dirsize
    planned 409 steps. Exact owners, reverse dependencies included, so a
    manifest edit that moves a launcher can't pass by naming two tools."""
    validate = _validate_module()
    infra = "repository-infrastructure"
    expected = {
        "agent-scratch": {"agent-scratch", infra},
        "agentctl": {"agent-teams", "agentctl", infra},
        "cpuset-alloc": {"dagrun", "experiment-runner", infra},
        "dirsize": {"dirsize", infra},
        "herdr-agent": {"agent-teams", "agentctl", infra},
        "herdr-chat": {"agent-teams", "agentctl", infra},
        "herdr-run": {"herdr-run", infra},
        "herdr-subagents": {"agent-teams", "agentctl", infra},
        "local-ci-hub": {"local-ci-hub", infra},
        "parallel-experiment-runner": {"experiment-runner", infra},
        "pr-landing-planner": {"merge-queue", "planner", infra},
        "run-agent-prompt": {"run-agent-prompt", infra},
        "tick-hub": {"tick-hub", infra},
        "wrkslots": {"wrkslots", infra},
        "wrkslots-shadow": {"wrkslots", infra},
        "wrkslots-soak": {"wrkslots", infra},
        "wrkviz": {"wrkviz", infra},
    }
    shared = {"dagrun", "engine-resolver", "rs-source-fingerprint"}
        # __pycache__ is git-ignored bytecode a parallel step may create;
    # every other entry still has to be a named launcher.
    assert {e.name for e in (REPO_ROOT / "common" / "bin").iterdir()
            if e.name != "__pycache__"} == set(expected) | shared
    for name, owners in expected.items():
        groups, _b, components, _cb = validate.selection_for([f"common/bin/{name}"])
        assert set(components) == owners, name
        assert set(groups) == {"hygiene"} | (
            {"python"} if name in {"wrkslots-shadow", "wrkslots-soak"} else set()), name
    for name in shared | {"brand-new-tool"}:
        assert validate.selection_for([f"common/bin/{name}"])[0] == validate.ALL_GROUPS
    # One real plan as the witness, rather than seventeen.
    monkeypatch.setattr(validate, "changed_paths", lambda _b: ["common/bin/dirsize"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    assert "python.repository-infrastructure.dispatch-wiring" in chosen
    assert not any(tag.startswith("vibe-talk.") for tag in chosen)


def test_node22_runtime_skip_names_the_graphs_setup_steps(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#867: the skip looked for a bare setup.node22, while the graph
    namespaces both setup steps, so an offline host got a red gate."""
    validate = _validate_module()
    steps, whole = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    # Every step that provisions Node, farmd's inline one included.
    setup = {t for t in whole if "provision-node22" in str(steps[t]["cmd"])}
    assert setup >= {"timeline.setup.node22", "vibe-talk.setup.node22",
                     "rust.farmd.dashboard-js"}

    def fake(provision_rc: int, node: str) -> object:
        def run(command: list[str], **kw: object) -> object:
            if "provision-node22" in command[0]:
                assert kw["timeout"] == max(
                    int(str(steps[t]["timeout"])) for t in setup)
                assert isinstance(kw["env"], dict)
                return validate.subprocess.CompletedProcess(
                    command, provision_rc, "", "download failed" if provision_rc else "")
            return validate.subprocess.CompletedProcess(command, 0, node, "")
        return run

    monkeypatch.setattr(validate.subprocess, "run", fake(1, "v16.20.2"))
    skips = validate._node22_runtime_skips(set(whole), {})
    assert {s.split("=", 1)[0] for s in skips} == setup
    assert all("host node v16.20.2 < 20" in s for s in skips)
    # Only the chosen setup step, and nothing when none is chosen.
    assert len(validate._node22_runtime_skips({"timeline.setup.node22", "rust.farmd.test"}, {})) == 1
    assert validate._node22_runtime_skips({"rust.farmd.test"}, {}) == []
    # Provisioning that succeeds skips nothing. A newer host node also
    # skips nothing today, and dagrun's setup step still reds there.
    monkeypatch.setattr(validate.subprocess, "run", fake(0, "v16.20.2"))
    assert validate._node22_runtime_skips(set(whole), {}) == []
    monkeypatch.setattr(validate.subprocess, "run", fake(1, "v22.23.3"))
    assert validate._node22_runtime_skips(set(whole), {}) == []

    def hung(command: list[str], **kw: object) -> object:
        if "provision-node22" in command[0]:
            return validate.subprocess.CompletedProcess(command, 1, "", "offline")
        raise validate.subprocess.TimeoutExpired(command, 30)

    monkeypatch.setattr(validate.subprocess, "run", hung)
    assert len(validate._node22_runtime_skips(set(whole), {})) == len(setup)


def test_run_emits_node_skips_with_the_graph_environment(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#867 wiring: the preflight sees the host mirror, and dagrun gets
    the skips. This seam is the one that broke originally."""
    validate = _validate_module()
    seen: list[tuple[list[str], dict[str, object]]] = []

    def fake(command: list[str], **kw: object) -> object:
        seen.append((command, kw))
        if "provision-node22" in command[0]:
            return validate.subprocess.CompletedProcess(command, 1, "", "offline")
        if command[0] == "node":
            return validate.subprocess.CompletedProcess(command, 0, "v16.20.2", "")
        return validate.subprocess.CompletedProcess(command, 0, "", "")

    monkeypatch.setattr(validate.subprocess, "run", fake)
    assert validate.run(frozenset(), frozenset(), all_contract=False,
                        host={"AGENT_UTILS_NODE_DIST_URL": "https://mirror.invalid/dist"},
                        gate_exclusive_phases=(["timeline.setup.node22"],
                                               ["rust.farmd.dashboard-js"])) == 0
    provisions = [kw for c, kw in seen if "provision-node22" in c[0]]
    assert len(provisions) == 1  # both phases share the attempt
    assert provisions[0]["env"]["AGENT_UTILS_NODE_DIST_URL"] == "https://mirror.invalid/dist"  # type: ignore[index]
    commands = [c for c, _kw in seen if any(x.endswith("dagrun") for x in c)]
    assert len(commands) == 2
    for command, tag in zip(commands, ("timeline.setup.node22",
                                       "rust.farmd.dashboard-js"), strict=True):
        skips = [command[i + 1] for i, x in enumerate(command) if x == "--skip"]
        assert {s.split("=", 1)[0] for s in skips} == {tag}


def test_the_chat_skill_runs_the_rust_test_that_reads_it(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2762: hygiene reads every skill, and one Rust test reads this one
    at runtime, so that file names the test rather than a whole lane."""
    assert "skills/agentctl-chat/SKILL.md" in (
        REPO_ROOT / "rs/agentctl/src/cli.rs").read_text()
    validate = _validate_module()
    monkeypatch.setattr(validate, "changed_paths",
                        lambda _b: ["skills/agentctl-chat/SKILL.md"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    assert "rust.agentctl.test" in chosen
    assert not any(tag.startswith("vibe-talk.") for tag in chosen)


def test_rust_only_runs_its_check_not_everything(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    for path in ("validation/rust-only/smoke.sh",
                 "validation/rust-only/fixtures/dag.json",
                 "validation/rust-only/Containerfile"):
        groups, _b, _c, _cb = validate.selection_for([path])
        assert set(groups) == {"hygiene", "rust"}, path
    monkeypatch.setattr(validate, "changed_paths",
                        lambda _b: ["validation/rust-only/smoke.sh"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    # A Python helper there can't inherit the directory's exemption,
    # since root mypy scans the whole checkout.
    assert "python" in validate.selection_for(
        ["validation/rust-only/helper.py"])[0]
    assert "rust.rust-only.check" in chosen
    assert not any(tag.startswith("vibe-talk.") for tag in chosen)


def test_makefile_runs_its_observers_not_everything(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    root_make = {t for t, s in steps.items()
                 if str(s.get("cmd", "")).startswith("make ")}
    assert root_make == {"repository.check.entrypoints",
                         "repository.check.python-types",
                         "repository.check.test-suite-selector"}
    monkeypatch.setattr(validate, "changed_paths", lambda _b: ["Makefile"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    assert root_make <= chosen
    # The tests that read the file's other targets as text.
    assert {"python.repository-infrastructure.cross-skip-accounting",
            "python.repository-infrastructure.package-contract",
            "python.repository-infrastructure.validation-graph"} <= chosen
    assert not any(tag.startswith(("vibe-talk.", "rust.", "cross."))
                   for tag in chosen)


def test_fragment_closure_follows_artifacts_and_caps() -> None:
    """Synthetic, because today's graph can't fail either branch: every
    cargo holder is already a dependent and no artifact edge is alone."""
    validate = _validate_module()

    def step(deps: list[str] | None = None, artifacts: list[str] | None = None,
             resources: dict[str, int] | None = None) -> dict[str, object]:
        return {"deps": deps or [], "labels": [],
                "artifact_deps": [{"step": a, "artifact": "x"} for a in artifacts or []],
                "hint": {"resources": resources or {}}}

    steps = {"repository.a": step(),
             "other.artifact": step(artifacts=["repository.a"]),
             "other.downstream": step(deps=["other.artifact"]),
             "other.cargo": step(resources={"cargo-target": 1}),
             "other.after-cargo": step(deps=["other.cargo"]),
             "other.unrelated": step(),
             "python-lifecycle.b": step(),
             "python.host": step(resources={"host-lifecycle": 1})}
    chosen = validate.fragment_steps(steps, ["validation/repository.dag.yaml"], set())
    assert chosen == {"repository.a", "other.artifact", "other.downstream",
                      "other.cargo", "other.after-cargo"}
    chosen = validate.fragment_steps(
        steps, ["validation/python-lifecycle.dag.yaml"], set())
    assert chosen == {"python-lifecycle.b", "python.host"}


def test_setup_runs_the_launcher_build_and_its_dependents(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    assert steps["repository.build.rust-launchers"]["cmd"] == "./setup rs"
    reached = validate._dependents(steps, {"repository.build.rust-launchers"})
    monkeypatch.setattr(validate, "changed_paths", lambda _b: ["setup"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    live = {t for t in reached
            if "disabled-optin" not in (steps[t].get("labels") or [])}
    assert live <= chosen
    assert {"repository.check.python-types", "repository.check.entrypoints",
            "python.repository-infrastructure.dispatch-wiring"} <= chosen
    assert not any(tag.startswith(("vibe-talk.", "python-lifecycle.", "timeline."))
                   for tag in chosen)
    # The root graph's memory ceiling bounds every step, so it stays global.
    assert validate.selection_for(["validation.dag.yaml"])[0] == validate.ALL_GROUPS


def test_node_scripts_run_every_consumer(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    for path in ("scripts/provision-node22", "scripts/with-node22"):
        name = path.rsplit("/", 1)[-1]
        consumers = {t for t, s in steps.items() if name in str(s.get("cmd"))}
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        live = {t for t in consumers
                if "disabled-optin" not in (steps[t].get("labels") or [])}
        assert live <= chosen, (path, sorted(live - chosen))
        assert not any(tag.startswith(("python-lifecycle.", "packages.", "cross."))
                       for tag in chosen)
        if path.endswith("provision-node22"):
            assert "python.repository-infrastructure.test" in chosen
    assert "provision-node22" in (REPO_ROOT / "scripts/validate_pin_set.py").read_text()
    for path in ("validation/editions.json", "validation/editions.tsv",
                 "validation/python-tools.txt"):
        assert validate.selection_for([path])[0] == validate.ALL_GROUPS


def test_every_cap_plans_every_holder(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Derived from the loader's include closure, because deleting one
    duplicate declaration would otherwise strand holders silently, and a
    stray unincluded fragment shouldn't make a real failure green."""
    import yaml
    from dagrun import io as dag_io

    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    root = REPO_ROOT / "validation.dag.yaml"
    sources, pending = [], [root]
    while pending:
        source = pending.pop()
        if source in sources:
            continue
        sources.append(source)
        document = yaml.safe_load(source.read_text()) or {}
        for raw, _ns, _after in dag_io._include_entries(document, str(source)):
            pending += dag_io._include_files(
                dag_io._resolve_include_path(raw, source, REPO_ROOT), raw, source)
    declarers: dict[str, list[str]] = {}
    for source in sources:
        document = yaml.safe_load(source.read_text()) or {}
        for resource in document.get("resource_caps") or {}:
            declarers.setdefault(resource, []).append(
                source.relative_to(REPO_ROOT).as_posix())
    assert declarers
    for resource, paths in sorted(declarers.items()):
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=paths: list(p))
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list", "--include-disabled"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        holders = {t for t, s in steps.items()
                   if validate._step_resources(s).get(resource)}
        assert holders and holders <= chosen, (resource, sorted(holders - chosen))


def test_makefile_observers_are_an_inventory() -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    # Exact commands: a wrapped or retargeted make breaks this rather
    # than narrowing silently.
    assert {t: str(s.get("cmd")) for t, s in steps.items()
            if re.search(r"\b(?:g?make|MAKE)\b", str(s.get("cmd")))} == {
        "repository.check.entrypoints": "make check-deps",
        "repository.check.python-types": "make mypy",
        "repository.check.test-suite-selector": "make check-test-suite-selector",
        "vibe-talk.check.contract":
            "cd vibe-talk && ../scripts/with-node22 make contract-check typecheck",
        "vibe-talk.check.scripts": "cd vibe-talk && make scripts-check"}
    tracked = subprocess.run(
        ["git", "ls-files"], cwd=REPO_ROOT, capture_output=True, text=True,
        check=True).stdout.splitlines()
    mentioning = {name for name in tracked
                  if name.rsplit(".", 1)[-1] in {"py", "rs", "sh", "mjs", "js"}
                  or "/" in name and "." not in name.rsplit("/", 1)[-1]}
    mentioning = {name for name in mentioning
                  if (REPO_ROOT / name).is_file()
                  and "Makefile" in (REPO_ROOT / name).read_text(errors="ignore")}
    assert mentioning == {
        "py/tests/test_cross_skip_accounting.py",
        "py/tests/test_packaging_infrastructure.py",
        "py/tests/test_timeline_pipeline.py",  # generated archive Makefile
        "py/tests/test_validation_graph_contract.py",
        "rs/wrkviz/src/build_render.rs", "rs/wrkviz/src/multi_team.rs",
        "rs/wrkviz/src/transcript_export.rs",  # archive, not the root file
        "py/tests/test_pid_namespace_init.py", "rs/wrkslotsd/src/tests.rs",
        "py/wrkviz/render.py", "py/wrkviz/multi_team.py",
        "py/wrkviz/transcript_export.py",
        # The namespace-creator inventory lists the root file as an allowed fallback and scans
        # it (#3460); neither observes its targets.
        "scripts/ci_plan.py", "py/tests/test_ci_plan.py",
        "scripts/validate.py"}
    # Every workflow run that mentions make, with its job and step gates.
    found = []
    for path in sorted((REPO_ROOT / ".github").rglob("*.yml")) + \
            sorted((REPO_ROOT / ".github").rglob("*.yaml")):
        import yaml
        document = yaml.safe_load(path.read_text()) or {}
        for job_name, job in (document.get("jobs") or {}).items():
            for step in job.get("steps") or []:
                if re.search(r"\b(?:g?make|MAKE)\b", str(step.get("run", ""))):
                    found.append((path.name, job_name, str(job.get("if", "")),
                                  str(step.get("if", "")), str(step["run"]).strip()))
    assert found == [
        ("cross-dagrun.yml", "python-minimum",
         "needs.plan.outputs.python == 'true'", "", "make check-deps"),
        ("cross-dagrun.yml", "python-minimum",
         "needs.plan.outputs.python == 'true'", "", "make check-python-packages"),
        ("vibe-talk.yml", "container", "", "", "make -C vibe-talk container-smoke")]

def test_vibe_makefile_runs_its_targets_not_the_suite(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    assert {t for t, s in steps.items()
            if "cd vibe-talk &&" in str(s.get("cmd"))
            and re.search(r"\bmake\b", str(s.get("cmd")))} == {
        "vibe-talk.check.contract", "vibe-talk.check.scripts"}
    monkeypatch.setattr(validate, "changed_paths", lambda _b: ["vibe-talk/Makefile"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    assert {"vibe-talk.check.contract", "vibe-talk.check.scripts",
            "python.repository-infrastructure.validation-graph"} <= chosen
    assert not any("browser" in tag for tag in chosen)


def test_the_containerfile_owes_its_workflow_not_the_suite() -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    assert not any("vibe-talk/Containerfile" in str(s.get("cmd"))
                   for s in steps.values())
    workflow = _workflow("vibe-talk.yml")
    assert "vibe-talk/**" in str(workflow.get(True))  # type: ignore[call-overload]
    runs = [run for job in workflow["jobs"].values() for run in _runs(job)]  # type: ignore[attr-defined]
    assert any("podman build" in r and "vibe-talk/Containerfile" in r for r in runs)
    assert any("container-smoke" in r for r in runs)
    groups, _b, _c, _cb = validate.selection_for(["vibe-talk/Containerfile"])
    assert set(groups) == {"hygiene"}
    assert validate.PATH_STEPS["vibe-talk/Containerfile"] == ("vibe-talk.test.unit",)


def test_vibe_prose_doesnt_buy_the_browser_suite(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    for path in ("vibe-talk/SETUP.md", "vibe-talk/docs/ui-rules.md",
                 "vibe-talk/systemd/vibe-talk-local-tts.service.example"):
        assert set(validate.selection_for([path])[0]) == {"hygiene"}, path
    # The two files unit tests actually read.
    assert "/README.md" in (REPO_ROOT / "vibe-talk/src/store/sqlite.rs").read_text()
    assert "vibe-talk.example.toml" in (REPO_ROOT / "vibe-talk/src/config.rs").read_text()
    for path in ("vibe-talk/README.md", "vibe-talk/vibe-talk.example.toml"):
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        assert "vibe-talk.test.unit" in chosen, path
        assert not any("browser" in tag for tag in chosen), path
    # Prompts and syntaxes are embedded, so they keep the suite.
    for path in ("vibe-talk/prompts/voice-agent-system.txt",
                 "vibe-talk/src/config.rs"):
        assert "vibe-talk" in validate.selection_for([path])[0]


def test_examples_run_dagrun_not_every_differential(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    monkeypatch.setattr(validate, "changed_paths",
                        lambda _b: ["examples/02-diamond.yaml"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    assert {"examples.run.python", "examples.run.rust"} <= chosen
    assert not any(tag.startswith("cross.agentctl.") for tag in chosen)


def test_shared_pyproject_runs_every_mypy_not_packages(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    monkeypatch.setattr(validate, "changed_paths", lambda _b: ["py/pyproject.toml"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    assert {"repository.check.python-types", "cross.check.mypy",
            "vibe-talk.check.scripts"} <= chosen
    assert any(tag.startswith("python-lifecycle.") for tag in chosen)
    assert not any(tag.startswith("packages.") for tag in chosen)


def test_vibe_readers_are_derived_from_the_tests() -> None:
    """Exact mentions inside vibe-talk and exact steps. A reader in a
    file that already mentions the name, or outside the directory, still
    needs review; this guard catches new files and dropped shards."""
    validate = _validate_module()
    unit = ("vibe-talk.test.unit",)
    assert {p: validate.PATH_STEPS[p] for p in validate.PATH_STEPS
            if p.startswith("vibe-talk/")} == {
        "vibe-talk/Makefile": ("vibe-talk.check.contract", "vibe-talk.check.scripts",
                               "python.repository-infrastructure.validation-graph"),
        "vibe-talk/README.md": unit + tuple(f"vibe-talk.test.page-{i}" for i in range(6)),
        "vibe-talk/vibe-talk.example.toml": unit,
        "vibe-talk/Containerfile": unit, "vibe-talk/QUICKSTART.md": unit,
        "vibe-talk/vibe-talk.env.example": unit, "vibe-talk/CHANGELOG.md": unit}
    exempt = [name for name, _g in validate.PREFIX_RULES
              if name.startswith("vibe-talk/") and not name.endswith("/")]
    tracked = subprocess.run(
        ["git", "ls-files", "vibe-talk"], cwd=REPO_ROOT, capture_output=True,
        text=True, check=True).stdout.splitlines()
    texts = {n: (REPO_ROOT / n).read_text(errors="ignore") for n in tracked
             if (REPO_ROOT / n).is_file() and (
                 n.rsplit(".", 1)[-1] in {"py", "rs", "sh", "mjs", "js", "ts",
                                          "mk", "yaml", "yml", "toml", "json"}
                 or n == "vibe-talk/Makefile")}
    mentions = {path: {n for n, text in texts.items()
                       if path.rsplit("/", 1)[-1] in text}
                for path in exempt if path != "vibe-talk/Makefile"}
    assert mentions == {'vibe-talk/Containerfile': {'vibe-talk/Cargo.toml', 'vibe-talk/tests/page_prebuilt.rs', 'vibe-talk/tests/containerfile.rs', 'vibe-talk/scripts/run.sh', 'vibe-talk/src/clock.rs', 'vibe-talk/scripts/test-run-sh.sh'}, 'vibe-talk/README.md': {'vibe-talk/tests/cache_bench.rs', 'vibe-talk/tests/link_url_chip_browser.py', 'vibe-talk/vibe-talk.example.toml', 'vibe-talk/scripts/run.sh', 'vibe-talk/tests/js/page/call.mjs', 'vibe-talk/src/documents.rs', 'vibe-talk/tests/root_page.rs', 'vibe-talk/tests/app_name.rs', 'vibe-talk/src/speakable.rs', 'vibe-talk/tests/js/page/links.mjs', 'vibe-talk/src/store/sqlite.rs', 'vibe-talk/build.rs', 'vibe-talk/tests/range_reads.rs', 'vibe-talk/tests/js/view/documents.test.mjs', 'vibe-talk/src/link_labels.rs', 'vibe-talk/src/render.rs', 'vibe-talk/tests/llm_summaries.rs', 'vibe-talk/tests/js/page/settings.mjs'}, 'vibe-talk/SETUP.md': {'vibe-talk/src/doctor.rs', 'vibe-talk/web/src/view/shell/welcome.ts'}, 'vibe-talk/CHANGELOG.md': {'vibe-talk/tests/js/view/documents.test.mjs', 'vibe-talk/tests/js/view/settings.test.mjs'}, 'vibe-talk/RELATED_WORK.md': set(), 'vibe-talk/QUICKSTART.md': {'vibe-talk/scripts/verify-deployment.sh', 'vibe-talk/tests/root_page.rs'}, 'vibe-talk/AGENTS.md': {'vibe-talk/src/glossary_references.rs'}, 'vibe-talk/docs/ui-rules.md': {'vibe-talk/tests/boot_guard_browser.py'}, 'vibe-talk/systemd/vibe-talk-local-tts.service.example': set(), 'vibe-talk/vibe-talk.example.toml': {'vibe-talk/tests/root_page.rs', 'vibe-talk/tests/app_name.rs', 'vibe-talk/tests/llm_summaries.rs', 'vibe-talk/src/config.rs', 'vibe-talk/tests/slack_live_ingest.rs', 'vibe-talk/tests/slack_deployment.rs'}, 'vibe-talk/vibe-talk.env.example': {'vibe-talk/tests/root_page.rs', 'vibe-talk/scripts/test-run-sh.sh', 'vibe-talk/scripts/run.sh'}}


def test_embed_runs_its_dependents(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    monkeypatch.setattr(validate, "changed_paths",
                        lambda _b: ["scripts/embed_userguides.py"])
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
    assert validate.main(["--base", "pinned", "--list"]) == 0
    chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
              if "  STEP  " in line}
    live = {t for t in validate._dependents(
        steps, {"repository.docs.embedded-userguides"})
        if "disabled-optin" not in (steps[t].get("labels") or [])}
    assert live <= chosen
    assert not any(tag.startswith(("vibe-talk.", "python-lifecycle."))
                   for tag in chosen)


def test_runner_scripts_run_every_command_consumer(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    for path in ("scripts/run_pytest_shard.py", "scripts/run_component_tests.py",
                 "scripts/check_standalone.py"):
        name = path.rsplit("/", 1)[-1][:-3]
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        consumers = {t for t, s in steps.items() if name in str(s.get("cmd"))}
        assert consumers <= chosen, (path, sorted(consumers - chosen))


def test_every_graph_script_runs_its_consumers(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    paths = sorted({m.removeprefix("../") for s in steps.values()
                    for m in re.findall(r"[\w./-]+", str(s.get("cmd")))
                    if "/" in m and (REPO_ROOT / m.removeprefix("../")).is_file()})
    assert len(paths) > 30
    # One plan per script: parse every script once, not once per plan.
    monkeypatch.setattr(validate, "_script_references",
                        functools.lru_cache(maxsize=None)(validate._script_references))
    for path in paths:
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list", "--include-disabled"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        consumers = {t for t, s in steps.items() if path in str(s.get("cmd"))}
        assert consumers <= chosen, (path, sorted(consumers - chosen))


def test_imported_script_modules_run_their_commands(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    validate = _validate_module()
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)
    for path, wrapper in (("scripts/private_tmp.py", "with-private-tmp"),
                          ("scripts/build_stamped.py", "check_dagrun_examples.py")):
        monkeypatch.setattr(validate, "changed_paths", lambda _b, p=path: [p])
        monkeypatch.setattr(validate, "changed_file_diffs", lambda _b, _p: {})
        assert validate.main(["--base", "pinned", "--list", "--include-disabled"]) == 0
        chosen = {line.split()[-1] for line in capsys.readouterr().out.splitlines()
                  if "  STEP  " in line}
        consumers = {t for t, s in steps.items() if wrapper in str(s.get("cmd"))}
        assert consumers and consumers <= chosen, (path, sorted(consumers - chosen))


def test_script_references_use_the_target_tree(tmp_path: Path) -> None:
    validate = _validate_module()
    assert "scripts" in validate.GRAPH_INPUTS
    assert validate._script_references('"""see helper.py"""\nx = "run helper.py now"\n') == set()
    assert "helper" in validate._script_references("def f():\n    import helper\n")
    assert "helper" in validate._script_references('x = "helper.py"\n')
    (tmp_path / "scripts").mkdir()
    (tmp_path / "scripts/checker.py").write_text("import helper\n")
    steps = {"a.check": {"cmd": "python3 scripts/checker.py", "deps": [], "labels": []},
             "b.other": {"cmd": "true", "deps": [], "labels": []}}
    assert validate.path_steps(steps, ["scripts/helper.py"], set(),
                               root=tmp_path) == {"a.check"}
    empty = tmp_path / "empty"; empty.mkdir()
    assert validate.path_steps(steps, ["scripts/helper.py"], set(),
                               root=empty) == set()
    assert "helper" in validate._script_references('x = "helper"\n')
