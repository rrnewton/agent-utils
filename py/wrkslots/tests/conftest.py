"""Source-checkout test configuration for the wrkslots distribution."""

from __future__ import annotations

import sys
from collections.abc import Sequence
from pathlib import Path


PY_ROOT = Path(__file__).resolve().parents[2]
if str(PY_ROOT) not in sys.path:
    sys.path.insert(0, str(PY_ROOT))

# The suite predates disk-image slots and exercises the plain-worktree
# representation; image slots have their own tests (test_slot_images.py and
# e2e_images.sh). New projects created by these tests therefore default to
# worktrees. Subprocesses inherit this.
import os  # noqa: E402

os.environ.setdefault("WRKSLOTS_INIT_REPRESENTATION", "worktree")
# The whole wrkslots suite runs with the lock-order assertion on
# (#2000); production leaves WRKSLOTS_LOCK_ORDER_CHECK unset.
os.environ["WRKSLOTS_LOCK_ORDER_CHECK"] = "1"
# No test reads this host's disk pools (#3485): admission points at an
# absent file beside this one, so a pool file the owner later writes
# can't refuse a fixture create or charge a real ledger. Tests that
# exercise admission point the variable at their own temporary file.
# Set before collection so every subprocess inherits it.
os.environ["DISK_POOLS_CONFIG"] = str(
    Path(__file__).resolve().parent / "no-disk-pools.toml"
)

import pytest  # noqa: E402

# No test reaches real sudo (#2685 wrkslots-tests-reach-real-sudo): the run is
# marked so every wrkslots sudo site refuses before it runs anything, refusals
# fail the session, and PR_SET_NO_NEW_PRIVS backs it in the kernel. Started
# before collection so every subprocess inherits it. INTERIM: off inside a
# gate until the owner decides (see sudo_guard.py).
from wrkslots.tests.sudo_guard import SudoGuard, summary_lines  # noqa: E402

_sudo_guard = SudoGuard.start(no_new_privs=True)

import load_quarantine  # noqa: E402
from gitconfig_guard import GlobalGitConfigGuard  # noqa: E402

# A git stand-in first on PATH for the whole session, so no process a git call
# leaves behind outlives the call (#2065; see git_stand_in.py). Started before
# collection so every subprocess inherits it.
from wrkslots.tests.git_stand_in import GitStandIn  # noqa: E402

_git_stand_in = GitStandIn.start()

# After each test, unmount any slot image it left mounted in its tmp_path
# (#1064 test-temp-and-mount-leaks).
from wrkslots.tests.image_teardown import pytest_runtest_teardown  # noqa: E402,F401


@pytest.fixture(autouse=True)
def idle_validation_run_host(
    request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Give each in-process test a host on which no validation run exists.

    A validation row's liveness is answered from this host's live processes,
    user-systemd units and control groups, after proving that this process
    sees the whole host.  Lifecycle shards run in their own user and PID
    namespaces and on hosts with no user bus, where that evidence is
    unreadable or the proof fails, and on a busy host the real unit
    population changes under the enumeration.  Neither is what those tests
    examine.  So this replaces the authority's host evidence, the retained
    unit control-group read, and the host-view proof that recovery also
    makes.  Recovery still reads its own process table and units through
    the functions those tests stub.  Tests that examine the evidence itself
    carry the ``validation_run_evidence`` marker and supply it themselves.
    Child processes get the same host from ``idle_validation_host``.
    """

    if request.node.get_closest_marker("validation_run_evidence") is not None:
        return
    from wrkslots import cli
    from wrkslots.tests.idle_validation_host import (
        no_retained_cgroup_members,
        no_validation_runs,
        whole_host_process_view,
    )

    monkeypatch.setattr(cli, "_validation_run_host_evidence", no_validation_runs)
    monkeypatch.setattr(cli, "_retained_unit_cgroup_members", no_retained_cgroup_members)
    monkeypatch.setattr(cli, "_assert_host_process_view", whole_host_process_view)


@pytest.fixture(autouse=True)
def no_host_eden_mounts(
    request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Give each in-process test a host with no Eden checkout mounted.

    The host cap census reads the real mount table, so a developer host
    carrying a dozen checkouts would refuse every stubbed Eden create
    and bend every cap count. Tests that examine the census supply
    their own table, through ``host_mounts`` or by replacing this seam,
    and a test of the reader itself carries the ``eden_host_mounts``
    marker and stubs the table under it. Child processes get the same
    host from ``idle_validation_host``.
    """

    if request.node.get_closest_marker("eden_host_mounts") is not None:
        return
    from wrkslots import cli
    from wrkslots.tests.idle_validation_host import no_eden_mounts

    monkeypatch.setattr(cli, "_eden_host_mount_table", no_eden_mounts)


def _pinned_census_users(paths: list[Path]) -> list[str]:
    """Processes whose cwd, root, executable or descriptors lie under ``paths``.

    One pass over /proc that skips entries vanishing mid-read, the way the Rust
    edition's audit snapshot reads it, so host churn cannot make it refuse.
    """

    targets = [str(path) for path in paths]
    users: list[str] = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit() or int(entry.name) == os.getpid():
            continue
        links = [entry / "cwd", entry / "root", entry / "exe"]
        try:
            links.extend((entry / "fd").iterdir())
        except OSError:
            pass
        for link in links:
            try:
                target = os.readlink(link)
            except OSError:
                continue
            if any(target == item or target.startswith(item + "/") for item in targets):
                users.append(f"PID {entry.name} {link.name} -> {target}")
    return users


@pytest.fixture
def pinned_process_evidence(
    request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Pin the host-wide process/path census for tests of registry judgment (#1084, #1091).

    The real census proves that no process on the whole host uses a slot path:
    three attempts, each discarded when any process's /proc entries change, in
    one 60-second budget.  On a loaded host (gate load averages of 100-235) it
    refuses, fail-closed, and every row that consulted it becomes UNKNOWN, so
    tests about registry verdicts failed on whatever the host was doing.  Pinned,
    the census answers "no process uses these paths" after checking that this is
    true with one churn-tolerant pass, and fails the test loudly if it is not:
    a test whose fixture really runs something in a slot needs the real census.
    Tests of process or liveness evidence carry the ``real_process_evidence``
    marker and keep it.
    """

    if request.node.get_closest_marker("real_process_evidence") is not None:
        return
    from wrkslots import cli

    def census(slot_paths: Sequence[Path], **_options: object) -> cli._ProcessPathCensus:
        users = _pinned_census_users(list(slot_paths))
        if users:
            pytest.fail(
                "pinned process census: a process uses a slot path, so this test depends on "
                "real process evidence; mark it real_process_evidence: " + "; ".join(users),
                pytrace=False,
            )
        return cli._ProcessPathCensus((), (), owner_cgroup_complete=True)

    monkeypatch.setattr(cli, "_capture_process_path_census", census)


def pytest_configure(config: pytest.Config) -> None:
    """Register this tree with the shared load quarantine (#1267, #3444).

    ``py/load_quarantine.py`` holds the one implementation both conftests
    use, because a session that also collects ``py/tests`` loads both
    and separate hooks deselected each other's expired cases -- which is
    every wrkslots component shard, since those pass both trees in one
    session. Without the git stand-in a host git wrapper's detached
    helper can outlive a case's own git calls in its slot (#2065), so
    this source also quarantines ``git_stand_in`` cases for such a
    session.
    """

    def needs_stand_in(item: pytest.Item) -> bool:
        return not _git_stand_in.on and item.get_closest_marker("git_stand_in") is not None

    load_quarantine.register(
        config,
        load_quarantine.Source(
            name="wrkslots",
            root=Path(__file__).resolve().parent,
            opt_in_env="WRKSLOTS_INCLUDE_QUARANTINED",
            quarantined_heading=(
                "load-quarantined cases excluded by default (#1267 wrkslots-load-robust, "
                "#1765 wrkslots-load-sensitive-gate-tests, #2065 hot-host-census-tests)"
            ),
            also_quarantine=needs_stand_in,
        ),
    )

#: Session-wide guard against tests writing the real global git config
#: (#1474 tests-rewrite-global-gitconfig). Started before collection so
#: subprocesses spawned by any test inherit the redirect.
_gitconfig_guard: GlobalGitConfigGuard | None = None


_gitconfig_guard = GlobalGitConfigGuard.start()


def pytest_sessionstart(session: pytest.Session) -> None:
    pass


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    del exitstatus
    sudo_entries = _sudo_guard.entries()
    _sudo_guard.cleanup()
    if sudo_entries:
        session.config._sudo_guard_entries = sudo_entries  # type: ignore[attr-defined]
        session.exitstatus = pytest.ExitCode.TESTS_FAILED
    # Read the stand-in's call log before its directory goes; the terminal
    # summary is written after this hook.
    session.config._git_stand_in_summary = _git_stand_in.summary()  # type: ignore[attr-defined]
    _git_stand_in.cleanup()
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
    stand_in = getattr(terminalreporter.config, "_git_stand_in_summary", "")
    if stand_in:
        terminalreporter.write_sep("=", "git stand-in (#2065)")
        terminalreporter.write_line(f"  {stand_in}")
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
