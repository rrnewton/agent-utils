"""Shared pytest fixtures for the dagrun Python tests.

The default auto-logging profile store (Feature D) writes CSVs to ``./.dagrun/profiles/``
relative to the CWD whenever a ``run``/``sweep`` executes without ``--perf-dir``/``--no-profile``.
To keep the test run hermetic (no writes into the repo checkout), an autouse fixture points
``$DAGRUN_PROFILE_DIR`` at a throwaway temp directory for every test. Tests that
specifically exercise the true default location or ``--no-profile`` unset this env var themselves.

A second autouse fixture makes the operator build width ambient-proof. ``select_build_jobs``
consults an intent captured from ``$CARGO_BUILD_JOBS`` at IMPORT, so a developer who happens to
have that variable exported turned ``test_build_job_cap.py`` and ``test_sizing.py`` red — a suite
whose verdict depends on the shell that launched it is not a suite. Every test therefore starts
from "the operator stated nothing", and the handful of tests that are ABOUT operator intent set it
for themselves.

A third isolates runner authority inherited when this suite is itself one delegated validation
node. Ordinary CLI unit cases still model fresh top-level invocations; the real nesting smokes
explicitly restore the captured authority to their subprocesses.

A fourth gives every test a private agentctl target-lock root. The production root is one
host-wide directory per user, and fixture panes such as ``w1:p1`` are real pane identities, so a
live agent or another checkout's validation holding the same pane (or the subagent workspace
allocation lock) would otherwise stall an unrelated test. In-process code only; a test that runs
agentctl as a subprocess still reaches the host root.

A session-wide guard (hooks at the bottom of this file) redirects global git
config to a per-session temp file and fails the session if the real
``~/.gitconfig`` changes content mid-run (#1474).

A fifth removes ``AGENT_UTILS_CROSS_COVERAGE_DIR`` and the per-case timing variables.
``scripts/validate.py`` exports them to every node of the graph it runs, this suite included, and
``cross/differential.py`` writes one coverage record there per verdict while timing-capable
runners write one normalized case record per invocation. A test that drives a harness's ``main``
would otherwise leave records that the outer run summarises as a node of its own.
"""

from __future__ import annotations

import os
from collections.abc import Iterator, Mapping
from pathlib import Path

import pytest

import load_quarantine
from agentctl import agent as agentctl_agent
from dagrun.perflog import PROFILE_DIR_ENV
from dagrun.sizing import BUILD_JOBS_ENV, OPERATOR_BUILD_JOBS_ENV
from gitconfig_guard import GlobalGitConfigGuard


_RUNNER_AUTHORITY_ENV = (
    "DAGRUN_DELEGATED_CGROUP",
    "DAGRUN_DELEGATED_UNBOXED",
    "DAGRUN_EXPECTED_OUTER_CPU_COUNT",
    "DAGRUN_EXPECTED_OUTER_MEMORY_MAX_BYTES",
    "DAGRUN_EXPECTED_RUNTIME_MAX_SEC",
    "DAGRUN_IN_SCOPE",
    "DAGRUN_OUTER_RUN",
    "DAGRUN_SCOPE_UNIT",
)
_INHERITED_RUNNER_AUTHORITY = {
    name: value for name in _RUNNER_AUTHORITY_ENV if (value := os.environ.get(name)) is not None
}


@pytest.fixture
def inherited_runner_authority_env() -> Mapping[str, str]:
    """Original outer-run authority for the few tests that deliberately nest real schedulers."""
    return dict(_INHERITED_RUNNER_AUTHORITY)


@pytest.fixture(autouse=True)
def _no_ambient_runner_authority(monkeypatch: pytest.MonkeyPatch) -> None:
    """Make CLI unit tests model a fresh invocation even under the delegated validation lane.

    The outer validator delegates its cgroup so real nested-scheduler smokes stay contained. That
    authority is not test input for hundreds of ordinary in-process CLI cases: inherited CPU and
    memory ceilings would otherwise rewrite their explicit fixtures. Tests that exercise actual
    nesting request ``inherited_runner_authority_env`` and restore it only to their subprocess.
    """
    for name in _RUNNER_AUTHORITY_ENV:
        monkeypatch.delenv(name, raising=False)


@pytest.fixture(autouse=True)
def _private_agentctl_target_locks(
    tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Resolve agentctl target locks under a per-test root, keeping the production lock name.

    Queues and pane/session aliases in one test still share the real flock and the production
    pane-identity hash, so the serialization contract is intact.
    """
    # Allocated here, before the test body runs: tests that forbid directory scans and random
    # temporaries while they write must not see a lock lookup do either.
    lock_root = tmp_path_factory.mktemp("agentctl-target-locks")
    lock_root.chmod(0o700)
    roots = (lock_root / "account", lock_root / "legacy")
    for root in roots:
        root.mkdir(mode=0o700)
    # A just-recorded refresh of the legacy lock files, so a lock lookup does not scan.
    (roots[0] / agentctl_agent._LEGACY_REFRESH_MARKER).touch(mode=0o600)

    def isolated_paths(name: str) -> tuple[str, str]:
        lock_name = agentctl_agent._target_lock_name(name)
        return str(roots[0] / lock_name), str(roots[1] / lock_name)

    monkeypatch.setattr(agentctl_agent, "_target_lock_paths", isolated_paths)


@pytest.fixture(autouse=True)
def _no_ambient_disk_pools(tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch) -> None:
    """Point disk-pool admission (#3485) at an absent host file.

    Gate and wrkslots tests here run real subprocesses, so a pool file
    an operator later enables on this host must not start charging
    their fixture directories. Tests that exercise pools set their own
    path after this fixture.
    """
    root = tmp_path_factory.mktemp("disk-pools")
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(root / "absent-disk-pools.toml"))


@pytest.fixture(autouse=True)
def _isolated_profile_store(
    tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch
) -> Iterator[Path]:
    """Redirect the default profile store to a per-test temp dir (no repo writes)."""
    store = tmp_path_factory.mktemp("profile_store")
    monkeypatch.setenv(PROFILE_DIR_ENV, str(store))
    yield store


@pytest.fixture(autouse=True)
def _no_ambient_operator_build_width(monkeypatch: pytest.MonkeyPatch) -> None:
    """Start every test from "the operator stated no build width".

    Both the module-level capture and the two environment variables are cleared, because they are
    read at different moments: the capture is what ``select_build_jobs`` consults in THIS
    interpreter, and the variables are what a subprocess or a re-exec would inherit. Leaving
    either behind lets a developer's shell decide whether the containment default is allowed to
    refine a step's width downward, which is the property ``test_build_job_cap.py`` exists to
    hold.
    """
    monkeypatch.delenv(BUILD_JOBS_ENV, raising=False)
    monkeypatch.delenv(OPERATOR_BUILD_JOBS_ENV, raising=False)
    monkeypatch.setattr("dagrun.sizing._OPERATOR_BUILD_JOBS", None)


@pytest.fixture(autouse=True)
def _no_ambient_cross_coverage_directory(monkeypatch: pytest.MonkeyPatch) -> None:
    """Keep verdicts reached in these tests out of an outer ``scripts/validate.py`` run's records.

    The per-case timing directory gets the same treatment for the same
    reason: fixture runners spawned by a test must not pollute the outer
    run's normalized inventory. Tests that are about the records set the
    variables themselves.
    """
    monkeypatch.delenv("AGENT_UTILS_CROSS_COVERAGE_DIR", raising=False)
    monkeypatch.delenv("AGENT_UTILS_CASE_TIMING_DIR", raising=False)
    monkeypatch.delenv("AGENT_UTILS_CASE_TIMING_NESTED", raising=False)

# New wrkslots projects created by these tests use plain worktrees; disk-image
# slots have their own tests under wrkslots/tests.
import os as _os  # noqa: E402

_os.environ.setdefault("WRKSLOTS_INIT_REPRESENTATION", "worktree")

# No test reaches real sudo (#2685 wrkslots-tests-reach-real-sudo): wrkslots
# sudo sites refuse in this marked run and refusals fail the session.
# INTERIM: off inside a gate until the owner decides (see sudo_guard.py).
from wrkslots.tests.sudo_guard import SudoGuard, summary_lines  # noqa: E402

_sudo_guard = SudoGuard.start(no_new_privs=False)


def pytest_configure(config: pytest.Config) -> None:
    """Register this tree with the shared load quarantine (#1403, #3444).

    ``py/load_quarantine.py`` holds the one implementation both conftests
    use, because a session that also collects ``py/wrkslots/tests`` loads
    both and separate hooks deselected each other's expired cases. This
    tree is the fallback source: items outside every registered tree,
    such as ``py/agentctl/foreign/tests``, belong to the general session
    this conftest describes.
    """

    load_quarantine.register(
        config,
        load_quarantine.Source(
            name="py/tests",
            root=Path(__file__).resolve().parent,
            opt_in_env="AGENTCTL_INCLUDE_QUARANTINED",
            quarantined_heading=(
                "load-quarantined cases excluded by default (#1403 restore-drill-load-flake)"
            ),
            fallback=True,
        ),
    )

#: Session-wide guard against tests writing the real global git config
#: (#1474 tests-rewrite-global-gitconfig). Started before collection so
#: subprocesses spawned by any test inherit the redirect.
_gitconfig_guard: GlobalGitConfigGuard | None = None


def pytest_sessionstart(session: pytest.Session) -> None:
    global _gitconfig_guard
    _gitconfig_guard = GlobalGitConfigGuard.start()


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    del exitstatus
    sudo_entries = _sudo_guard.entries()
    _sudo_guard.cleanup()
    if sudo_entries:
        session.config._sudo_guard_entries = sudo_entries  # type: ignore[attr-defined]
        session.exitstatus = pytest.ExitCode.TESTS_FAILED
    if _gitconfig_guard is None:
        return
    try:
        status, message = _gitconfig_guard.check()
        session.config._gitconfig_guard_result = (status, message)  # type: ignore[attr-defined]
        session.config._gitconfig_guard_sentinel_note = (  # type: ignore[attr-defined]
            _gitconfig_guard.sentinel_note()
        )
        if status == "fail":
            session.exitstatus = pytest.ExitCode.TESTS_FAILED
    finally:
        _gitconfig_guard.cleanup()


def pytest_terminal_summary(terminalreporter: pytest.TerminalReporter) -> None:
    # #2685: the guard's state, in the summary so that -q (every gate shard) keeps it.
    terminalreporter.write_line(_sudo_guard.header())
    sudo_entries = getattr(terminalreporter.config, "_sudo_guard_entries", [])
    if sudo_entries:
        terminalreporter.write_sep("=", "sudo guard (#2685): FAILED")
        for line in summary_lines(sudo_entries):
            terminalreporter.write_line(line)
    guard_result = getattr(terminalreporter.config, "_gitconfig_guard_result", None)
    if guard_result is not None:
        status, message = guard_result
        if status != "ok":
            terminalreporter.write_sep("=", "global git config guard (#1474)")
            terminalreporter.write_line(f"  {status}: {message}")
    sentinel_note = getattr(terminalreporter.config, "_gitconfig_guard_sentinel_note", "")
    if sentinel_note:
        terminalreporter.write_sep("=", "global git config guard (#1474)")
        terminalreporter.write_line(f"  note: {sentinel_note}")


@pytest.fixture(autouse=True)
def _fake_muse_catalogue(tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch) -> None:
    if "AGENTCTL_MUSE_BIN" in os.environ:
        return
    root = tmp_path_factory.mktemp("muse-catalogue")
    fake = root / "muse"
    fake.write_text("#!/bin/sh\n" + "".join(f"echo {m}\n" for m in ['a-model', 'chosen', 'chosen-model', 'example-model', 'fake-muse-model', 'fixture-a', 'fixture-model', 'fixture-muse-a', 'kiki_gb300_mxfp8_6p2_840_nwr', 'live-model', 'offline', 'recovery-model', 'selected-model', 'shared-model', 'structured', 'synthetic-muse-model']))
    fake.chmod(0o700)
    monkeypatch.setenv("AGENTCTL_MUSE_BIN", str(fake))


@pytest.fixture(autouse=True)
def _own_working_directory(monkeypatch: pytest.MonkeyPatch) -> None:
    """A test ends in the directory it began in.

    ``agentctl -C DIR`` changes directory, also when a test calls it in this process. The tests
    after it then ran elsewhere, and ``python -m dagrun`` found no module there (#700).
    """
    monkeypatch.chdir(os.getcwd())


@pytest.fixture(autouse=True)
def _private_local_validate_ledger(tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch) -> None:
    """Tests driving validate.main mustn't append fake local runs."""
    monkeypatch.setenv(
        "AGENT_UTILS_LOCAL_VALIDATE_LEDGER",
        str(tmp_path_factory.mktemp("local-validate") / "ledger.jsonl"))
