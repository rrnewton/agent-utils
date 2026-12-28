"""Finish through the host relay, and offline slots in finish (#3493 finish-relay).

A slot box binds the control directory read-only, so the owner's
`wrkslots finish` can neither take the configuration lock inside the box nor
be run from outside, where its owner is not in the caller's ancestry. These
tests run the real shim in a real slot slice scope, with the host entry
behind the real user manager, against throwaway registries made by a real
`create`; and they run finish in-process against slots created with and
without `--offline-reason`, with the network seams instrumented so "no
network call" is a counted fact rather than an absent error.
Fixtures are temporary registries only.
"""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots_cli
from wrkslots import relay
from wrkslots.tests.test_create_offline import _break_remote
from wrkslots.tests.test_create_text_rust import _fixture, _git
from wrkslots.tests.test_relay_core import _relay_log, _require_user_manager, _shim

AU_ROOT = Path(__file__).resolve().parents[3]
MACHINE = "node-a"

pytestmark = pytest.mark.ordinary_environment(
    reason="relay proof reads host /proc holder ancestry and the user manager (#2935)"
)


def _remote_fixture(base: Path) -> Path:
    """A project whose origin is a separate bare repository, so a slot's commits start unpushed."""

    root = _fixture(base)
    upstream = base / "upstream-repo"
    _git(base, "clone", "-q", "--bare", str(upstream), str(base / "remote.git"))
    _git(upstream, "remote", "set-url", "origin", str(base / "remote.git"))
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    return root


def _lose_remote(base: Path) -> None:
    """Make the recorded remote unreachable without changing its URL."""

    (base / "remote.git").rename(base / "remote.gone")


def _create_args(root: Path, slot: str, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = {
        "project_root": str(root),
        "machine": MACHINE,
        "slot": slot,
        "slot_type": "agent",
        "coordinator_authorized": True,
        "agent": f"agent-{slot}",
        "task": "task-1",
        "purpose": "finish relay",
        "owner_pid": os.getpid(),
        "coordinator_pid": os.getpid(),
        "task_scope_unit": None,
        "task_scope_invocation_id": None,
        "repo": ["repo=../upstream-repo"],
        "remote": [],
        "remote_url": [],
        "branch": [f"repo=suite/{slot}"],
        "start": [],
        "override_disk_floor": False,
        "representation": "config",
        "format": "human",
        "wait_lock": 0.0,
        "offline_reason": None,
    }
    values.update(overrides)
    return argparse.Namespace(**values)


def _make_slot(root: Path, slot: str, **overrides: object) -> Path:
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        rc = wrkslots_cli._cmd_create(_create_args(root, slot, **overrides))
    assert rc == 0
    return root / "worktrees" / slot / "repo"


def _make_sleeper_owned_slot(root: Path, slot: str) -> subprocess.Popen[bytes]:
    """A slot whose recorded owner is a live process outside this one's ancestry.

    The create runs from inside the sleeper's own shell, so the owner is in
    the creating process's ancestry; the shell then execs `sleep`, which
    keeps its pid and start time, so the recorded identity stays valid.
    """

    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    script = (
        f"{sys.executable} -m wrkslots --project-root {root} --machine {MACHINE} "
        f"create {slot} --agent agent-{slot} --task task-1 --purpose sleeper "
        "--slot-type agent --coordinator-authorized --coordinator-pid $$ "
        f"--owner-pid $$ --repo repo=../upstream-repo --branch repo=suite/{slot} "
        ">/dev/null && exec sleep 600"
    )
    proc = subprocess.Popen(["sh", "-c", script], env=env)
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        try:
            created = any(row["slot"] == slot for row in _active(root)["slots"])
        except FileNotFoundError:
            created = False
        if created:
            return proc
        if proc.poll() is not None:
            raise AssertionError("the sleeper's create failed")
        time.sleep(0.2)
    proc.kill()
    raise AssertionError("the sleeper's create never finished")


def _stop(proc: subprocess.Popen[bytes]) -> None:
    if proc.poll() is None:
        proc.send_signal(signal.SIGKILL)
    proc.wait(timeout=30)


def _active(root: Path) -> dict[str, list[dict[str, object]]]:
    data: dict[str, list[dict[str, object]]] = json.loads(
        (root / "worktrees" / f"ACTIVE.{MACHINE}.json").read_text()
    )
    return data


def _row(root: Path, slot: str) -> dict[str, object]:
    for row in _active(root)["slots"]:
        if row["slot"] == slot:
            return row
    raise AssertionError(f"slot {slot} missing")


def _finish_argv(slot: str, *extra: str, generation: int = 1, pid: int | None = None) -> list[str]:
    return [
        "finish", slot, "--agent", f"agent-{slot}",
        "--owner-pid", str(os.getpid() if pid is None else pid),
        "--expected-generation", str(generation),
        "--validation", "relay finish check", *extra,
    ]


def _commit(checkout: Path, name: str) -> str:
    (checkout / name).write_text(f"{name}\n")
    _git(checkout, "add", name)
    _git(checkout, "commit", "-q", "-m", f"add {name}")
    return _git(checkout, "rev-parse", "HEAD")


def _finish_args(root: Path, slot: str, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = {
        "project_root": str(root),
        "machine": MACHINE,
        "slot": slot,
        "agent": f"agent-{slot}",
        "owner_pid": os.getpid(),
        "expected_generation": 1,
        "validation": ["offline finish check"],
        "limitation": None,
        "discard_unaccounted": False,
        "archive_ignored": False,
        "discard_ignored": False,
        "wait_lock": 0.0,
    }
    values.update(overrides)
    return argparse.Namespace(**values)


def _run_finish(root: Path, slot: str, **overrides: object) -> tuple[int, str, str]:
    stdout, stderr = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        rc = wrkslots_cli._cmd_finish(_finish_args(root, slot, **overrides))
    return rc, stdout.getvalue(), stderr.getvalue()


class _NetworkSpy:
    """Counts the two seams finish reaches a remote through, and delegates."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch) -> None:
        self.fetches: list[Path] = []
        self.listings: list[str] = []
        real_fetch = wrkslots_cli._GitVcs.fetch_remote
        real_list = wrkslots_cli._GitVcs._ls_remote_inventory
        spy = self

        def fetch(self_vcs: object, checkout: Path, *args: object, **kwargs: object) -> object:
            spy.fetches.append(checkout)
            return real_fetch(self_vcs, checkout, *args, **kwargs)  # type: ignore[arg-type]

        def listing(self_vcs: object, repository: Path, url: str, *args: object, **kwargs: object) -> object:
            spy.listings.append(url)
            return real_list(self_vcs, repository, url, *args, **kwargs)  # type: ignore[arg-type]

        monkeypatch.setattr(wrkslots_cli._GitVcs, "fetch_remote", fetch)
        monkeypatch.setattr(wrkslots_cli._GitVcs, "_ls_remote_inventory", listing)

    @property
    def calls(self) -> int:
        return len(self.fetches) + len(self.listings)


# ---------------------------------------------------------------- the relay


def test_finish_is_on_the_relay_allowlist() -> None:
    assert "finish" in relay.RELAY_VERBS
    assert relay.RELAY_VERBS == {
        "adopt", "heartbeat", "write-handoff", "finish", "release", "transfer-owner",
    }


def test_finish_relays_from_slot_box_for_its_own_slot(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-a")
    result = _shim(root, _finish_argv("slot-a"), slice_slot="slot-a")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "recorded handoff slot=slot-a generation=1" in result.stdout
    handoff = _row(root, "slot-a")["handoff"]
    assert isinstance(handoff, dict) and handoff["validation"] == ["relay finish check"]
    log = _relay_log(root)
    assert [entry["event"] for entry in log] == ["accepted", "verdict"]
    assert log[0]["verb"] == "finish" and log[1]["exit_code"] == 0
    # No second handoff, and the registry shows exactly one finish event.
    again = _shim(root, _finish_argv("slot-a"), slice_slot="slot-a")
    assert again.returncode == 3
    assert "already has a recorded handoff" in again.stderr


def test_relayed_finish_records_what_a_direct_finish_records(tmp_path: Path) -> None:
    _require_user_manager()
    relayed_root = _fixture(tmp_path / "relayed")
    direct_root = _fixture(tmp_path / "direct")
    _make_slot(relayed_root, "slot-a")
    _make_slot(direct_root, "slot-a")
    result = _shim(relayed_root, _finish_argv("slot-a"), slice_slot="slot-a")
    assert result.returncode == 0, result.stdout + result.stderr
    rc, _out, err = _run_finish(direct_root, "slot-a", validation=["relay finish check"])
    assert rc == 0, err

    def shape(root: Path) -> dict[str, object]:
        handoff = _row(root, "slot-a")["handoff"]
        assert isinstance(handoff, dict)
        return {
            key: value
            for key, value in handoff.items()
            if key not in ("recorded_at", "continuation")
        }

    assert shape(relayed_root) == shape(direct_root)


def test_finish_relay_refuses_another_slot(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-a")
    _make_slot(root, "slot-b")
    result = _shim(root, _finish_argv("slot-b"), slice_slot="slot-a")
    assert result.returncode == 3, result.stdout + result.stderr
    assert "relay proof refused" in result.stderr
    assert _row(root, "slot-b")["handoff"] is None


def test_finish_relay_refuses_a_forged_owner(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path / "case")
    sleeper = _make_sleeper_owned_slot(root, "slot-a")
    try:
        result = _shim(root, _finish_argv("slot-a", pid=sleeper.pid), slice_slot="slot-a")
        assert result.returncode == 3, result.stdout + result.stderr
        assert "relay proof refused" in result.stderr
        assert _row(root, "slot-a")["handoff"] is None
    finally:
        _stop(sleeper)


def test_finish_relay_refuses_a_dead_owner(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path / "case")
    sleeper = _make_sleeper_owned_slot(root, "slot-a")
    pid = sleeper.pid
    _stop(sleeper)
    result = _shim(root, _finish_argv("slot-a", pid=pid), slice_slot="slot-a")
    assert result.returncode == 3, result.stdout + result.stderr
    assert _row(root, "slot-a")["handoff"] is None


def test_finish_relay_refuses_a_wrong_generation(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-a")
    result = _shim(root, _finish_argv("slot-a", generation=2), slice_slot="slot-a")
    assert result.returncode == 3, result.stdout + result.stderr
    assert "generation" in result.stderr
    assert _row(root, "slot-a")["handoff"] is None


_CLAIMS = [
    ["--coordinator-pid", "1"],
    ["--coordinator-pid=1"],
    ["--coordinator-authorized"],
    ["--coordinator-a"],
    ["--reopen"],
]


@pytest.mark.parametrize("claim", _CLAIMS)
def test_finish_shim_never_sends_a_coordinator_claim(tmp_path: Path, claim: list[str]) -> None:
    """Finish has no coordinator flags, so the box's own parser stops a claim first."""

    _require_user_manager()
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-a")
    result = _shim(root, _finish_argv("slot-a", *claim), slice_slot="slot-a")
    assert result.returncode == 2, result.stdout + result.stderr
    assert "unrecognized arguments" in result.stderr
    assert _row(root, "slot-a")["handoff"] is None
    assert _relay_log(root) == []


@pytest.mark.parametrize("claim", _CLAIMS)
def test_finish_host_refuses_a_forged_coordinator_claim_frame(
    tmp_path: Path, claim: list[str]
) -> None:
    """A frame a lane built by hand never reaches the argument parser or the registry."""

    _require_user_manager()
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-a")
    frame = relay._encode_frame(
        {
            "v": 1,
            "verb": "finish",
            "raw_arguments": [*_finish_argv("slot-a", *claim)],
            "cwd": str(root),
            "machine_env": None,
        }
    )
    env = dict(os.environ)
    env["WRKSLOTS_RELAY_HOST"] = "1"
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    result = subprocess.run(
        [sys.executable, "-m", "wrkslots"],
        input=frame, capture_output=True, check=False, timeout=120, env=env,
    )
    assert result.returncode == 3, result.stdout + result.stderr
    assert b"relay refuses coordinator claims on finish" in result.stderr
    assert _row(root, "slot-a")["handoff"] is None
    assert _relay_log(root) == []


def test_the_claim_check_reads_every_spelling_and_stops_at_the_separator() -> None:
    claim = relay._carries_coordinator_claim
    assert claim(["finish", "x", "--coordinator-pid", "5"])
    assert claim(["finish", "x", "--coordinator-pid=5"])
    assert claim(["transfer-owner", "x", "--reopen"])
    assert claim(["finish", "x", "--coordinator-auth"])
    assert not claim(["finish", "x", "--validation", "ok", "--limitation", "none"])
    assert not claim(["finish", "x", "--validation", "a --reopen note"])
    assert not claim(["finish", "x", "--", "--coordinator-pid"])
    assert not claim(["transfer-owner", "x", "--reason", "handover"])


def test_finish_relay_still_refuses_a_dirty_tree(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path / "case")
    checkout = _make_slot(root, "slot-a")
    (checkout / "scratch.txt").write_text("not committed\n")
    result = _shim(root, _finish_argv("slot-a"), slice_slot="slot-a")
    assert result.returncode == 3, result.stdout + result.stderr
    assert "dirty or has untracked" in result.stderr
    assert _row(root, "slot-a")["handoff"] is None


def test_finish_relay_still_refuses_an_unpushed_commit(tmp_path: Path) -> None:
    _require_user_manager()
    root = _remote_fixture(tmp_path / "case")
    checkout = _make_slot(root, "slot-a")
    sha = _commit(checkout, "work.txt")
    result = _shim(root, _finish_argv("slot-a"), slice_slot="slot-a")
    assert result.returncode == 3, result.stdout + result.stderr
    assert "unaccounted" in result.stderr and sha[:12] in result.stderr
    assert _row(root, "slot-a")["handoff"] is None


def test_unboxed_finish_still_demands_the_owner_in_its_ancestry(tmp_path: Path) -> None:
    """Outside a box nothing relays, and the ancestry proof is exactly as strict as before."""

    root = _fixture(tmp_path / "case")
    sleeper = _make_sleeper_owned_slot(root, "slot-a")
    try:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(AU_ROOT / "py")
        for name in ("WRKSLOTS_BOX", "WRKSLOTS_SANDBOX", "WRKSLOTS_SLOT", "WRKSLOTS_RELAY_HOST"):
            env.pop(name, None)
        result = subprocess.run(
            [sys.executable, "-m", "wrkslots", "--project-root", str(root),
             "--machine", MACHINE, *_finish_argv("slot-a", pid=sleeper.pid)],
            capture_output=True, text=True, check=False, timeout=300, env=env,
        )
        assert result.returncode == 3, result.stdout + result.stderr
        assert f"owner PID {sleeper.pid} is not in the invoking process ancestry" in result.stderr
        assert _row(root, "slot-a")["handoff"] is None
        assert not (root / "worktrees" / "relay-log").exists()
    finally:
        _stop(sleeper)


# ------------------------------------------------------------ offline slots


def test_offline_slot_finish_makes_no_network_call(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _break_remote(tmp_path / "case")
    _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    spy = _NetworkSpy(monkeypatch)
    rc, out, err = _run_finish(root, "slot-off", limitation=["kept for review"])
    assert rc == 0, err
    assert spy.calls == 0, (spy.fetches, spy.listings)
    assert "recorded handoff slot=slot-off generation=1" in out
    handoff = _row(root, "slot-off")["handoff"]
    assert isinstance(handoff, dict)
    limitations = handoff["limitations"]
    assert limitations[0] == "kept for review"
    assert len(limitations) == 2
    assert limitations[1] == (
        "slot declared offline at create (proxy answered 403): finish made no remote "
        "probe, so commit accounting rests on the checkout's recorded remote-tracking "
        "refs, not on a fresh listing of the remote"
    )
    # No persisted format changed: the row still carries no offline field.
    assert "offline_reason" not in _row(root, "slot-off")


def test_online_slot_finish_still_probes_the_remote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-on")
    spy = _NetworkSpy(monkeypatch)
    rc, _out, err = _run_finish(root, "slot-on")
    assert rc == 0, err
    assert spy.fetches, "an online slot's finish must still refresh its remote"
    handoff = _row(root, "slot-on")["handoff"]
    assert isinstance(handoff, dict) and handoff["limitations"] == []


def test_online_slot_with_an_unreachable_remote_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _remote_fixture(tmp_path / "case")
    _make_slot(root, "slot-on")
    _lose_remote(tmp_path / "case")
    spy = _NetworkSpy(monkeypatch)
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _run_finish(root, "slot-on")
    assert "ls-remote" in str(caught.value)
    assert spy.calls >= 1
    assert _row(root, "slot-on")["handoff"] is None


def test_offline_declaration_belongs_to_one_slot_lifetime(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    _make_slot(root, "slot-on")
    config = wrkslots_cli._load_config(str(root), MACHINE)
    state = wrkslots_cli._load_active(config)
    off = next(item for item in state.slots if item.slot == "slot-off")
    on = next(item for item in state.slots if item.slot == "slot-on")
    assert wrkslots_cli._slot_offline_reason(config, off) == "proxy answered 403"
    assert wrkslots_cli._slot_offline_reason(config, on) is None
    # A later slot that reuses the name, with another creation time, doesn't inherit it.
    import dataclasses

    reborn = dataclasses.replace(off, created_at="2099-01-01T00:00:00+00:00")
    assert wrkslots_cli._slot_offline_reason(config, reborn) is None


def test_a_registry_without_an_event_log_judges_online(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    config = wrkslots_cli._load_config(str(root), MACHINE)
    off = next(
        item for item in wrkslots_cli._load_active(config).slots if item.slot == "slot-off"
    )
    events = root / "worktrees" / f"EVENTS.{MACHINE}"
    moved = root / "worktrees" / "EVENTS.moved"
    events.rename(moved)
    try:
        assert wrkslots_cli._slot_offline_reason(config, off) is None
    finally:
        moved.rename(events)


def test_offline_finish_refuses_an_unpublished_commit_and_says_what_to_do(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _break_remote(tmp_path / "case")
    checkout = _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    sha = _commit(checkout, "work.txt")
    spy = _NetworkSpy(monkeypatch)
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _run_finish(root, "slot-off")
    message = str(caught.value)
    assert sha[:12] in message and "unaccounted" in message
    assert "declared offline at create (proxy answered 403)" in message
    assert "asked the remote nothing" in message
    assert "--discard-unaccounted" in message
    assert spy.calls == 0
    assert _row(root, "slot-off")["handoff"] is None


def test_offline_finish_counts_only_recorded_remote_tracking_refs_as_published(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _break_remote(tmp_path / "case")
    checkout = _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    sha = _commit(checkout, "work.txt")
    # What a successful push through the team's network route leaves behind.
    _git(checkout, "update-ref", "refs/remotes/origin/suite/slot-off", sha)
    spy = _NetworkSpy(monkeypatch)
    rc, out, err = _run_finish(root, "slot-off")
    assert rc == 0, err
    assert "accounting landed=0 open=1 unaccounted=0" in out
    assert spy.calls == 0


def test_offline_finish_can_bundle_an_unpublished_commit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _break_remote(tmp_path / "case")
    checkout = _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    sha = _commit(checkout, "work.txt")
    spy = _NetworkSpy(monkeypatch)
    rc, out, err = _run_finish(root, "slot-off", discard_unaccounted=True)
    assert rc == 0, err
    assert f"unaccounted {sha}" in out
    bundles = [line for line in out.splitlines() if line.startswith("discard_bundle=")]
    assert len(bundles) == 1 and Path(bundles[0].split("=", 1)[1]).is_file()
    handoff = _row(root, "slot-off")["handoff"]
    assert isinstance(handoff, dict) and handoff["discarded_unaccounted"] == [sha]
    assert spy.calls == 0


def test_offline_finish_still_checks_the_recorded_remote_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _break_remote(tmp_path / "case")
    _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    upstream = tmp_path / "case" / "upstream-repo"
    _git(upstream, "remote", "set-url", "origin", str(tmp_path / "case" / "another-remote"))
    spy = _NetworkSpy(monkeypatch)
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _run_finish(root, "slot-off")
    assert "URL changed" in str(caught.value)
    assert spy.calls == 0
    assert _row(root, "slot-off")["handoff"] is None


def test_slot_blockers_for_an_offline_slot_names_no_remote_blocker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _remote_fixture(tmp_path / "case")
    _make_slot(root, "slot-off", offline_reason="proxy answered 403")
    _make_slot(root, "slot-on")
    _lose_remote(tmp_path / "case")
    config = wrkslots_cli._load_config(str(root), MACHINE)
    spy = _NetworkSpy(monkeypatch)
    rc, _out, err = _run_finish(root, "slot-off")
    assert rc == 0, err
    records = {item.slot: item for item in wrkslots_cli._load_active(config).slots}
    blockers = wrkslots_cli._slot_blockers(config, records["slot-off"], wrkslots_cli._GitVcs())
    assert spy.calls == 0
    assert not [item for item in blockers if item["kind"] == "checkout-unsafe"], blockers
    # An online slot on the same unreachable remote keeps the blocker.
    online = wrkslots_cli._slot_blockers(config, records["slot-on"], wrkslots_cli._GitVcs())
    assert [item for item in online if item["kind"] == "checkout-unsafe"], online
    assert spy.calls >= 1
