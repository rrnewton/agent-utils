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
import datetime as dt  # noqa: E402
import os  # noqa: E402

os.environ.setdefault("WRKSLOTS_INIT_REPRESENTATION", "worktree")
# The whole wrkslots suite runs with the lock-order assertion on
# (#2000); production leaves WRKSLOTS_LOCK_ORDER_CHECK unset.
os.environ["WRKSLOTS_LOCK_ORDER_CHECK"] = "1"

import pytest  # noqa: E402

# No test reaches real sudo (#2685 wrkslots-tests-reach-real-sudo): the run is
# marked so every wrkslots sudo site refuses before it runs anything, refusals
# fail the session, and PR_SET_NO_NEW_PRIVS backs it in the kernel. Started
# before collection so every subprocess inherits it. INTERIM: off inside a
# gate until the owner decides (see sudo_guard.py).
from wrkslots.tests.sudo_guard import SudoGuard, summary_lines  # noqa: E402

_sudo_guard = SudoGuard.start(no_new_privs=True)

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


#: Setting this takes the controlled user bus down; the fixture returns it.
_USER_BUS_DOWN = "WRKSLOTS_TEST_USER_BUS_DOWN"


@pytest.fixture
def controlled_user_bus(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> str:
    """One `busctl` answer for both editions (#3253 hosted-flake-conditions).

    `shell-command` reads its fixture, then asks `busctl --user status`
    whether the boxed shell can keep the pane's process ID; that call
    is shell-command's only bus call in either edition. The shell
    differential ran the editions one after the other against the
    runner's real bus and treated Python's answer as the host's
    settled state, so a bus that dropped Python's probe and answered
    Rust's a moment later reddened the Eden case on hosted run
    50850395178 -- Python refused, Rust printed slot-a's line, and
    the assertion didn't even show Python's stderr. The same Eden
    registry printed fine in shards 13 and 23, which is what left the
    sequential probes as the only moving part.

    Nothing in a printed-line case needs a real user manager: the
    probe's whole effect is one boolean, and no scope is ever
    entered. The stand-in answers only the exact status call, argument
    count included, so a changed probe in either edition fails the
    printed-line cases instead of skipping them. The returned
    environment name gives the refusal its own case: set it and the
    bus is down, whatever the inherited environment said.

    This is a named fixture rather than an autouse one because
    `test_slot_images` shells genuinely need the real bus, and a case
    that really enters a scope mustn't have its StartTransientUnit
    call answered here; the census callers go by absolute path either
    way. The shell-command differential requests it for its whole
    module, while a case elsewhere that prints one shell line among
    other work, like the validate-root legacy case, requests it by
    name. Every edition subprocess inherits the caller's PATH, with
    the session's git stand-in still findable behind this directory.
    """
    directory = tmp_path / "user-bus-bin"
    directory.mkdir()
    busctl = directory / "busctl"
    busctl.write_text(
        "#!/bin/sh\n"
        'if [ "$#" -ne 3 ] || [ "$*" != "--user status org.freedesktop.systemd1" ]; then\n'
        '    echo "unexpected busctl call: $*" >&2\n'
        "    exit 97\n"
        "fi\n"
        f'[ -n "${{{_USER_BUS_DOWN}:-}}" ] && exit 1\n'
        "exit 0\n"
    )
    busctl.chmod(0o755)
    monkeypatch.delenv(_USER_BUS_DOWN, raising=False)
    inherited = os.environ.get("PATH", "")
    monkeypatch.setenv(
        "PATH", f"{directory}{os.pathsep}{inherited}" if inherited else str(directory)
    )
    return _USER_BUS_DOWN


#: Opt-in for load-quarantined cases (#1267 wrkslots-load-robust).
_QUARANTINE_ENV = "WRKSLOTS_INCLUDE_QUARANTINED"


@pytest.hookimpl(tryfirst=True)
def pytest_collection_modifyitems(
    config: pytest.Config, items: list[pytest.Item]
) -> None:
    """Exclude load-quarantined cases by default (#1267).

    Cases marked ``load_quarantine`` failed in gates under host load and
    passed solo; they stay runnable on demand with
    ``WRKSLOTS_INCLUDE_QUARANTINED=1`` or ``-m load_quarantine``.  This runs
    before the shard plugin partitions the collection, so shards stay
    disjoint and complete over the cases that remain, and every excluded
    case is named below and in the terminal summary.
    """

    if os.environ.get(_QUARANTINE_ENV) == "1":
        return
    markexpr = config.getoption("markexpr", default="") or ""
    if "load_quarantine" in markexpr:
        return
    kept: list[pytest.Item] = []
    quarantined: list[pytest.Item] = []
    expired: list[str] = []
    today = dt.date.today()
    for item in items:
        marker = item.get_closest_marker("load_quarantine")
        expires = issue = None
        if marker is not None:
            expires, issue = marker.kwargs.get("expires"), marker.kwargs.get("issue", "?")
        if expires is not None and today > dt.date.fromisoformat(str(expires)):
            # A dated quarantine ends by itself: the case runs again, and the
            # summary names it with its issue, so it is never forgotten.
            expired.append(f"{item.nodeid} (expired {expires}, {issue})")
            kept.append(item)
        elif marker is not None:
            quarantined.append(item)
        elif not _git_stand_in.on and item.get_closest_marker("git_stand_in") is not None:
            # Without the stand-in a host git wrapper's detached helper can
            # outlive the case's own git calls in its slot (#2065).
            quarantined.append(item)
        else:
            kept.append(item)
    if quarantined:
        config.hook.pytest_deselected(items=quarantined)
        items[:] = kept
    config._quarantined_nodeids = [item.nodeid for item in quarantined]  # type: ignore[attr-defined]
    config._quarantine_expired = expired  # type: ignore[attr-defined]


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
    expired = getattr(terminalreporter.config, "_quarantine_expired", [])
    if expired:
        terminalreporter.write_sep("=", "load quarantines past their expiry run again")
        for line in expired:
            terminalreporter.write_line(f"  expired: {line}")
    nodeids = getattr(terminalreporter.config, "_quarantined_nodeids", [])
    if nodeids:
        terminalreporter.write_sep(
            "=", "load-quarantined cases excluded by default (#1267 wrkslots-load-robust, #1765 wrkslots-load-sensitive-gate-tests, #2065 hot-host-census-tests)"
        )
        for nodeid in nodeids:
            terminalreporter.write_line(f"  quarantined: {nodeid}")
        terminalreporter.write_line(
            "  run them with WRKSLOTS_INCLUDE_QUARANTINED=1 or -m load_quarantine"
        )
