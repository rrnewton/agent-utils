"""Idempotent bring-up and session-cache tests.

"Idempotent" is asserted by counting the CREATE calls across repeated runs, not by checking that
the second run returns the same ids — identical ids with a second workspace quietly created behind
them would pass the weaker check.
"""

from __future__ import annotations

import json
import os
import subprocess
import threading
import time
from typing import cast

import pytest

import herdr_run.state as state
from herdr_run.identity import current_boot_id, process_start_ticks
from herdr_run.state import open_lock_file, pane_lock_path
from herdr_run.client import HerdrClient
from herdr_run.config import Config
from herdr_run.errors import ConfigError, HerdrUnavailable
from herdr_run.evict import scan_session
from herdr_run.session import cache_path, resolve_target, tab_label_for
from tests.herdr_fake import FakeHerdrClient


@pytest.fixture(autouse=True)
def _isolated_account_state(tmp_path: object, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(state, "_account_home", lambda: os.path.join(str(tmp_path), "account-home"))


def _config(tmp_path: str, **kwargs: object) -> Config:
    base: dict[str, object] = {"project_root": tmp_path, "spool_dir": "spool"}
    base.update(kwargs)
    return Config(**base)  # type: ignore[arg-type]


def _client(fake: FakeHerdrClient) -> HerdrClient:
    # The fake implements the methods the session layer uses; the cast keeps the production
    # signature honest without a runtime dependency on a live server.
    return cast(HerdrClient, fake)


def test_first_run_creates_workspace_and_renames_the_default_tab(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    target = resolve_target(_client(fake), _config(root), "widget-coord")

    assert target.created == ("workspace", "tab")
    assert target.tab_label == "widget-coord"
    # The default tab is RENAMED, not supplemented: a fresh workspace must end with exactly one tab.
    workspace = fake.workspaces[target.workspace_id]
    assert len(workspace.tabs) == 1
    assert workspace.tabs[target.tab_id].label == "widget-coord"


def test_second_run_creates_nothing(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "widget-coord")
    creates_after_first = [call for call in fake.calls if call.startswith("create_")]

    second = resolve_target(_client(fake), config, "widget-coord")

    assert second.pane_id == first.pane_id
    assert second.created == ()
    assert second.from_cache is True
    assert [call for call in fake.calls if call.startswith("create_")] == creates_after_first

    path = cache_path(config)
    assert os.stat(os.path.dirname(path)).st_mode & 0o777 == 0o700
    assert os.stat(path).st_mode & 0o777 == 0o600
    assert os.stat(f"{path}.lock").st_mode & 0o777 == 0o600


def test_second_agent_reuses_the_workspace_and_adds_only_a_tab(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "widget-coord")
    second = resolve_target(_client(fake), config, "widget-lander")

    assert second.workspace_id == first.workspace_id
    assert second.created == ("tab",)
    assert second.pane_id != first.pane_id
    assert len(fake.workspaces) == 1


def test_partial_state_is_completed_not_recreated(tmp_path: object) -> None:
    """Workspace exists, tab does not: only the tab is created."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    fake.create_workspace(label="agent-cmds", cwd=root)
    target = resolve_target(_client(fake), _config(root), "widget-dbi")
    assert target.created == ("tab",)
    assert len(fake.workspaces) == 1


def test_starts_the_server_when_absent(tmp_path: object) -> None:
    fake = FakeHerdrClient(server_running=False)
    target = resolve_target(_client(fake), _config(str(tmp_path)), "agent")
    assert fake.started_server is True
    assert "server" in target.created


def test_concurrent_first_resolution_across_projects_creates_session_once(
    tmp_path: object,
) -> None:
    """The account-global resolution lock closes the lookup-then-create race."""

    class BlockingFirstCreate(FakeHerdrClient):
        def __init__(self) -> None:
            super().__init__()
            self.entered = threading.Event()
            self.release = threading.Event()
            self._count_lock = threading.Lock()
            self.create_count = 0

        def create_workspace(self, *, label: str, cwd: str) -> tuple[str, str, str]:
            with self._count_lock:
                self.create_count += 1
                ordinal = self.create_count
            if ordinal == 1:
                self.entered.set()
                if not self.release.wait(timeout=5.0):
                    raise AssertionError("test did not release the first workspace creation")
            return super().create_workspace(label=label, cwd=cwd)

    root = str(tmp_path)
    project_one = os.path.join(root, "project-one")
    project_two = os.path.join(root, "project-two")
    os.makedirs(project_one)
    os.makedirs(project_two)
    configs = (_config(project_one), _config(project_two))
    fake = BlockingFirstCreate()
    targets: list[object] = []
    failures: list[BaseException] = []

    def resolve(config: Config) -> None:
        try:
            targets.append(resolve_target(_client(fake), config, "agent"))
        except BaseException as exc:
            failures.append(exc)

    first = threading.Thread(target=resolve, args=(configs[0],), daemon=True)
    first.start()
    assert fake.entered.wait(timeout=5.0), "first resolver never reached workspace creation"
    second = threading.Thread(target=resolve, args=(configs[1],), daemon=True)
    second.start()
    try:
        second.join(timeout=0.1)
        assert second.is_alive(), "second resolver bypassed the account-global session lock"
    finally:
        fake.release.set()
        first.join(timeout=5.0)
        second.join(timeout=5.0)

    assert failures == []
    assert not first.is_alive() and not second.is_alive()
    assert fake.create_count == 1
    assert len(fake.workspaces) == 1
    assert len(targets) == 2


# --- the cache is an optimisation, never an authority --------------------------------------------


def test_cache_is_rejected_when_the_pane_is_gone(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")

    # Simulate the human closing the tab out from under us.
    workspace = fake.workspaces[first.workspace_id]
    workspace.tabs.clear()

    second = resolve_target(_client(fake), config, "agent")
    assert second.from_cache is False
    assert second.created == ("tab",)


def test_cache_is_rejected_when_the_tab_label_moved(tmp_path: object) -> None:
    """A cached pane whose tab was renamed must not be typed into: it is somebody else's tab now."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    fake.rename_tab(first.tab_id, "someone-elses-tab")

    second = resolve_target(_client(fake), config, "agent")
    assert second.from_cache is False
    assert second.tab_id != first.tab_id


def test_cache_is_rejected_when_the_workspace_label_moved(tmp_path: object) -> None:
    """A live pane id is not authority when its workspace has become somebody else's."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    fake.workspaces[first.workspace_id].label = "someone-elses-workspace"

    second = resolve_target(_client(fake), config, "agent")

    assert second.from_cache is False
    assert second.workspace_id != first.workspace_id
    assert fake.workspaces[second.workspace_id].label == config.workspace
    assert fake.workspaces[first.workspace_id].label == "someone-elses-workspace"


def test_corrupt_cache_is_ignored_rather_than_fatal(tmp_path: object) -> None:
    root = str(tmp_path)
    config = _config(root)
    path = cache_path(config)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as handle:
        handle.write("{not json at all")

    target = resolve_target(_client(FakeHerdrClient()), config, "agent")
    assert target.from_cache is False
    # And it is rewritten as valid JSON.
    with open(path, encoding="utf-8") as handle:
        assert isinstance(json.load(handle), dict)


def test_invalid_utf8_cache_is_ignored_rather_than_escaping(tmp_path: object) -> None:
    root = str(tmp_path)
    config = _config(root)
    path = cache_path(config)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(b"\xff\xfe")

    target = resolve_target(_client(FakeHerdrClient()), config, "agent")

    assert target.from_cache is False
    with open(path, encoding="utf-8") as handle:
        assert isinstance(json.load(handle), dict)


def test_no_cache_forces_re_resolution(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    resolve_target(_client(fake), config, "agent")
    second = resolve_target(_client(fake), config, "agent", use_cache=False)
    assert second.from_cache is False
    assert second.created == ()  # re-resolved from labels, nothing new created


# --- ambiguity is refused, not guessed ------------------------------------------------------------


def test_split_tab_is_refused(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    target = resolve_target(_client(fake), config, "agent")
    fake.workspaces[target.workspace_id].tabs[target.tab_id].pane_ids.append("extra:p9")

    with pytest.raises(HerdrUnavailable, match="unsplit tab"):
        resolve_target(_client(fake), config, "agent", use_cache=False)


# --- tab naming ------------------------------------------------------------------------------------


def test_tab_label_default_is_the_agent_name() -> None:
    assert tab_label_for(Config(project_root="/tmp/dev-widget"), "widget-coord") == "widget-coord"


def test_tab_label_schema_supports_project_placeholder() -> None:
    config = Config(tab_name="{project}-{agent}", project_root="/tmp/dev-widget")
    assert tab_label_for(config, "kvm") == "dev-widget-kvm"


def test_unknown_placeholder_is_a_clear_error() -> None:
    config = Config(tab_name="{nope}")
    with pytest.raises(ConfigError, match=r"plain \{agent\} and \{project\}"):
        tab_label_for(config, "agent")


# --- the pane cap ----------------------------------------------------------------------------------
#
# Two directions, because a cap that refuses everything also passes a refusal test. The positive
# control is "the cap fires when a NEW tab would exceed it"; the negative controls are "an agent
# that already has its tab is never locked out" and "one below the cap still gets a tab".


def _fill_workspace(
    fake: FakeHerdrClient, config: Config, agents: int, *, busy: bool = False
) -> str:
    """Bring up ``agents`` tabs (one pane each) and return the workspace id.

    With ``busy``, every filler pane reports a running command, so none can be replaced and the
    cap has to refuse.
    """
    workspace_id = ""
    for index in range(agents):
        target = resolve_target(_client(fake), config, f"filler-{index}", use_cache=False)
        workspace_id = target.workspace_id
        if busy:
            fake.busy_panes.add(target.pane_id)
    return workspace_id


def test_pane_cap_refuses_a_new_tab_once_the_workspace_is_full(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_panes=3)
    _fill_workspace(fake, config, 3, busy=True)

    creates_before = [call for call in fake.calls if call.startswith("create_")]
    with pytest.raises(HerdrUnavailable, match="max_panes is 3") as caught:
        resolve_target(_client(fake), config, "one-agent-too-many", use_cache=False)
    # Refused BEFORE creating anything: the workspace must not grow past the cap even by one, and
    # the refusal must not leave a half-built tab behind for the next sweep to puzzle over.
    assert len(fake.panes()) == 3
    assert [call for call in fake.calls if call.startswith("create_")] == creates_before
    # Every tab is running a command, so none was closed, and the refusal says why for each.
    assert fake.closed_tabs == []
    assert "None of its 3 tab(s) could be replaced" in str(caught.value)


def test_pane_cap_leaves_room_up_to_the_limit(tmp_path: object) -> None:
    """The cap must not be off-by-one: the Nth tab is allowed, the (N+1)th is not."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_panes=3)
    _fill_workspace(fake, config, 2)

    target = resolve_target(_client(fake), config, "third-agent", use_cache=False)
    assert target.created == ("tab",)
    assert len(fake.panes()) == 3


def test_pane_cap_never_locks_an_agent_out_of_its_existing_tab(tmp_path: object) -> None:
    """A cap that can break work in progress is a cap that gets switched off."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_panes=3)
    _fill_workspace(fake, config, 3)

    again = resolve_target(_client(fake), config, "filler-0", use_cache=False)
    assert again.created == ()
    assert again.tab_label == "filler-0"


def test_pane_cap_of_zero_is_unlimited(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_panes=0)
    _fill_workspace(fake, config, 5)

    target = resolve_target(_client(fake), config, "sixth-agent", use_cache=False)
    assert target.created == ("tab",)
    assert len(fake.panes()) == 6


def test_pane_cap_names_the_remedy_rather_than_only_refusing(tmp_path: object) -> None:
    """A refusal an agent cannot act on just becomes a stuck agent."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_panes=1)
    _fill_workspace(fake, config, 1, busy=True)

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "another", use_cache=False)
    message = str(caught.value)
    assert "herdr-run reap" in message
    assert "max_panes" in message


def _idle_session_leader() -> subprocess.Popen[bytes]:
    """Start a real process that leads its own session and has nothing else in it: an idle shell."""
    child = subprocess.Popen(["setsid", "sleep", "60"])
    deadline = time.monotonic() + 10
    while scan_session(child.pid).shell_sid != child.pid:
        assert time.monotonic() < deadline, "setsid child never became a session leader"
        time.sleep(0.01)
    return child


def _record_finished_run(
    config: Config, pane_id: str, tab_id: str, agent: str, age: float, shell: int
) -> None:
    """Plant one finished run in ``pane_id``, its completion marker aged ``age`` seconds."""
    directory = os.path.join(config.project_root, config.spool_dir, "runs", f"run-{agent}")
    os.makedirs(directory)
    document = {
        "agent": agent,
        "pane_id": pane_id,
        "run_id": f"run-{agent}",
        "exit_code": 0,
        "tab": {"id": tab_id, "label": agent},
        "workspace": {"id": "w1", "label": config.workspace},
        "readiness": {
            "shell_pid": shell,
            "shell_start_ticks": process_start_ticks(shell),
            "boot_id": current_boot_id(),
        },
    }
    with open(os.path.join(directory, "meta.json"), "w", encoding="utf-8") as handle:
        json.dump(document, handle)
    marker = os.path.join(directory, "exit_code")
    with open(marker, "w", encoding="utf-8") as handle:
        handle.write("0\n")
    stamp = time.time() - age
    os.utime(marker, (stamp, stamp))


def test_a_new_agent_takes_over_the_least_recently_used_idle_tab_once_the_idle_pool_is_full(
    tmp_path: object,
) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_idle_tabs=3)
    _fill_workspace(fake, config, 2)
    fillers = fake.panes()
    child = _idle_session_leader()
    try:
        for index, pane in enumerate(fillers):
            fake.busy_panes.discard(pane.pane_id)
            fake.shell_pids[pane.pane_id] = child.pid
            _record_finished_run(
                config, pane.pane_id, pane.tab_id, f"filler-{index}", 60 - 30 * index, child.pid
            )

        # Below the cap a new agent gets a tab of its own, and the idle ones are left alone.
        fresh = resolve_target(_client(fake), config, "below", use_cache=False)
        assert fresh.created == ("tab",)
        assert fresh.reservation is None

        # At the cap the least recently used idle tab (filler-0, finished 60 s ago) is taken over.
        config = _config(root, max_idle_tabs=2)
        taken = resolve_target(_client(fake), config, "newcomer", use_cache=False)
    finally:
        child.kill()
        child.wait()
    assert (taken.tab_id, taken.pane_id) == (fillers[0].tab_id, fillers[0].pane_id)
    assert taken.created == ()
    assert taken.reservation is not None and taken.reservation.pane_id == taken.pane_id
    assert f"rename_tab({fillers[0].tab_id},newcomer)" in fake.calls
    assert fake.closed_tabs == []
    taken.reservation.lock.close()


def test_pane_cap_replaces_the_least_recently_used_idle_tab(tmp_path: object) -> None:
    """At the cap, an idle tab gives way to the newcomer instead of the newcomer being refused."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root, max_panes=3)
    _fill_workspace(fake, config, 3, busy=True)
    panes = fake.panes()
    victim = panes[1]
    fake.busy_panes.discard(victim.pane_id)
    child = _idle_session_leader()
    try:
        fake.shell_pids[victim.pane_id] = child.pid
        target = resolve_target(_client(fake), config, "newcomer", use_cache=False)
    finally:
        child.kill()
        child.wait()

    assert target.created == ("tab",)
    assert fake.closed_tabs == [victim.tab_id]
    assert len(fake.panes()) == 3
    assert victim.pane_id not in {pane.pane_id for pane in fake.panes()}


# --- dead restored panes are replaced, never reused (#2583) ---------------------------------------
#
# A Herdr restore whose saved directory is gone leaves the pane listed (with a restore_error, or
# at least with no process behind it) but dead. Bring-up must close that tab and re-create it
# under the same label instead of choosing the dead pane again on every run.

_RESTORE_ERROR = "Saved directory is unavailable. Restore the directory and restart this session."


def _kill_pane(fake: FakeHerdrClient, pane_id: str, *, restore_error: bool) -> None:
    if restore_error:
        fake.restore_errors[pane_id] = _RESTORE_ERROR
    else:
        fake.dead_panes.add(pane_id)


def test_restore_failed_pane_is_replaced_on_the_cache_path(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)

    second = resolve_target(_client(fake), config, "agent")

    assert second.from_cache is False
    assert second.pane_id != first.pane_id
    assert second.tab_id != first.tab_id
    assert fake.closed_tabs == [first.tab_id]
    workspace = fake.workspaces[second.workspace_id]
    assert workspace.tabs[second.tab_id].label == "agent"
    # The cache is republished with the new ids, and a third run reuses the new pane as-is.
    with open(cache_path(config), encoding="utf-8") as handle:
        cached = json.load(handle)
    entry = next(iter(cached.values()))
    assert entry["pane_id"] == second.pane_id
    assert entry["tab_id"] == second.tab_id
    third = resolve_target(_client(fake), config, "agent")
    assert third.from_cache is True
    assert third.pane_id == second.pane_id
    assert fake.closed_tabs == [first.tab_id]


def test_restore_failed_pane_is_replaced_without_cache(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id != first.pane_id
    assert fake.closed_tabs == [first.tab_id]


def test_pane_not_found_pane_is_replaced_on_both_paths(tmp_path: object) -> None:
    for use_cache in (True, False):
        root = str(tmp_path)
        fake = FakeHerdrClient()
        config = _config(root)
        first = resolve_target(_client(fake), config, "agent")
        _kill_pane(fake, first.pane_id, restore_error=False)

        second = resolve_target(_client(fake), config, "agent", use_cache=use_cache)

        assert second.pane_id != first.pane_id
        assert fake.closed_tabs == [first.tab_id]


def test_live_pane_is_never_replaced(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    fake.busy_panes.add(first.pane_id)

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []


def test_dead_pane_in_another_workspace_is_never_replaced(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    other_id, other_tab, other_pane = fake.create_workspace(label="someone-else", cwd=root)
    _kill_pane(fake, other_pane, restore_error=True)

    target = resolve_target(_client(fake), config, "agent")

    assert target.workspace_id != other_id
    assert fake.closed_tabs == []
    assert other_tab in fake.workspaces[other_id].tabs


def test_ambiguous_process_info_failure_closes_nothing(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    fake.fail_process_info = True

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []


def test_replacement_refuses_while_another_run_holds_the_pane_lock(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)

    lock = open_lock_file(pane_lock_path(first.pane_id))
    try:
        import fcntl

        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        with pytest.raises(HerdrUnavailable) as caught:
            resolve_target(_client(fake), config, "agent", use_cache=False)
    finally:
        lock.close()
    assert caught.value.exit_code == 69
    assert fake.closed_tabs == []


def test_pane_revived_before_the_close_is_not_closed(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=False)
    # Two dead answers (cache check, label check); the under-lock re-check finds a live shell.
    fake.revive_dead_after[first.pane_id] = 2

    second = resolve_target(_client(fake), config, "agent")

    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []


def test_tab_split_between_listings_is_not_closed(tmp_path: object) -> None:
    """A live sibling that appears under the lock must survive: the close would kill it too."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.split_on_next_list = first.tab_id

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "agent", use_cache=False)

    assert caught.value.exit_code == 69
    assert "refusing to close it with a live sibling inside" in str(caught.value)
    assert fake.closed_tabs == []
    assert len(fake.workspaces[first.workspace_id].tabs[first.tab_id].pane_ids) == 2


def test_restore_error_plus_unenveloped_process_info_failure_refuses(tmp_path: object) -> None:
    """A timeout behind a restore error proves nothing: refuse 69, close nothing."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.fail_process_info = True

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "agent", use_cache=False)

    assert caught.value.exit_code == 69
    assert "without a Herdr error envelope" in str(caught.value)
    assert fake.closed_tabs == []


def test_restore_error_with_a_live_process_is_not_replaced(tmp_path: object) -> None:
    """A person may restart a restore-failed pane in place; its answering process proves life."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.restarted_panes.add(first.pane_id)

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []


def test_error_body_merely_mentioning_pane_not_found_is_not_dead(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    fake.lookalike_panes.add(first.pane_id)

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []


def test_just_started_server_replaces_only_confirmed_restore_errors(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=False)
    fake._server_running = False

    second = resolve_target(_client(fake), config, "agent")

    # The server this run started may still be restoring: a bare pane_not_found waits.
    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []

    _kill_pane(fake, first.pane_id, restore_error=True)
    fake._server_running = False
    third = resolve_target(_client(fake), config, "agent")
    assert third.pane_id != first.pane_id
    assert fake.closed_tabs == [first.tab_id]


def test_failed_recreate_reports_and_the_next_run_recovers(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.fail_create_tab = True

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "agent", use_cache=False)

    assert caught.value.exit_code == 69
    assert "next run will re-create it" in str(caught.value)
    assert fake.closed_tabs == [first.tab_id]

    fake.fail_create_tab = False
    recovered = resolve_target(_client(fake), config, "agent", use_cache=False)
    assert recovered.pane_id != first.pane_id
    assert fake.workspaces[recovered.workspace_id].tabs[recovered.tab_id].label == "agent"


def test_same_label_dead_pane_in_another_workspace_is_untouched(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    other_id, other_tab, other_pane = fake.create_workspace(label="someone-else", cwd=root)
    fake.rename_tab(other_tab, "agent")
    _kill_pane(fake, other_pane, restore_error=True)

    target = resolve_target(_client(fake), config, "agent")

    assert target.workspace_id != other_id
    assert fake.closed_tabs == []
    assert other_tab in fake.workspaces[other_id].tabs


def test_restore_error_cleared_before_the_close_refuses(tmp_path: object) -> None:
    """A restart in place clears the restore error: stale survey evidence must not close."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.dead_panes.add(first.pane_id)
    fake.clear_restore_on_next_list = first.pane_id

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "agent", use_cache=False)

    assert caught.value.exit_code == 69
    assert "no longer carries its restore error" in str(caught.value)
    assert fake.closed_tabs == []


def test_restore_error_plus_other_envelope_code_is_not_dead(tmp_path: object) -> None:
    """An envelope proves Herdr answered, not that the process is gone."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.lookalike_panes.add(first.pane_id)

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id == first.pane_id
    assert fake.closed_tabs == []


def test_non_json_preview_is_never_a_death_verdict() -> None:
    """The exit-0 non-JSON preview is stdout content, never an error envelope."""
    from herdr_run.session import _error_code, _is_pane_not_found
    from herdr_run.textfmt import quote

    preview = '{"error":{"code":"pane_not_found"}} trailing words'
    text = f"pane process-info w1:p1: herdr returned non-JSON output: {quote(preview)}"
    assert _error_code(text) is None
    assert not _is_pane_not_found(text)


def test_quoted_envelope_drives_a_full_replacement(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=False)
    fake.quote_dead_errors = True

    second = resolve_target(_client(fake), config, "agent", use_cache=False)

    assert second.pane_id != first.pane_id
    assert fake.closed_tabs == [first.tab_id]


def test_unquoted_escaped_envelope_is_never_decoded() -> None:
    """Escaped quotes inside an UNQUOTED detail are not display() quoting: no decoding."""
    from herdr_run.session import _error_code

    text = 'pane process-info w1:p1: request failed: "{\\"error\\":{\\"code\\":\\"pane_not_found\\"}}"'
    assert _error_code(text) is None


def test_just_started_server_with_stale_restore_error_refuses(tmp_path: object) -> None:
    """The verdict truly relied on the restore error (just-started server): a restore
    error that clears on the re-list must refuse, not close."""
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.dead_panes.add(first.pane_id)
    fake.clear_restore_on_next_list = first.pane_id
    fake._server_running = False

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "agent")

    assert caught.value.exit_code == 69
    assert "no longer carries its restore error" in str(caught.value)
    assert fake.closed_tabs == []


def test_failed_close_reports_plainly_and_leaves_state_as_is(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeHerdrClient()
    config = _config(root)
    first = resolve_target(_client(fake), config, "agent")
    _kill_pane(fake, first.pane_id, restore_error=True)
    fake.failing_close.add(first.tab_id)
    creates_before = [call for call in fake.calls if call.startswith("create_tab")]

    with pytest.raises(HerdrUnavailable) as caught:
        resolve_target(_client(fake), config, "agent", use_cache=False)

    assert caught.value.exit_code == 69
    assert first.tab_id in fake.workspaces[first.workspace_id].tabs
    assert [call for call in fake.calls if call.startswith("create_tab")] == creates_before
