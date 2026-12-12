"""Deterministic TTL teardown against fixture repositories (#1293 slice 4).

Teardown always removes: a pushed rescue, and a failed rescue held by the
verified bundle, both end with the checkout gone and the receipt kept.
"""

from __future__ import annotations

from collections.abc import Iterator
from pathlib import Path

import dataclasses

import pytest

from wrkslots import cli
from wrkslots.tests.test_census_cost import _config
from wrkslots.tests.test_ttl_rescue import _git, _remote_ref, _repo


def test_teardown_after_successful_rescue_removes_checkout(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/y")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")

    receipt = cli._execute_ttl_teardown(
        repo, slot="slot-c", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-c.bundle",
        config=dataclasses.replace(
            _config(tmp_path), salvage_push_remotes=(str(remote),)
        ),
    )

    assert receipt["removed"] is True
    assert not repo.exists()
    entry = next(
        item for item in receipt["rescue"]["rescued"] if item["branch"] == "feat/y"
    )
    assert entry["pushed"] is True
    assert _remote_ref(remote, entry["rescue_ref"]) == entry["wip_commit"]


def test_failed_rescue_still_tears_down_after_the_bundle(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")

    receipt = cli._execute_ttl_teardown(
        repo, slot="slot-d", date_str="20261114", remote="missing-remote",
        bundle_path=tmp_path / "bundles" / "slot-d.bundle",
    )

    assert receipt["removed"] is True
    assert not repo.exists()
    bundle = Path(str(receipt["rescue"]["bundle"]))
    assert bundle.is_file()
    import subprocess

    listed = subprocess.run(
        ["git", "bundle", "list-heads", str(bundle)],
        check=True, capture_output=True, text=True,
    ).stdout
    assert head in listed


def _slot_record(config: cli.Config, repo: Path, remote: Path) -> cli.ActiveRecord:
    coordinator = cli.ProcessIdentity(1, 1, "boot", "host", "/fixture")
    if repo.exists():
        _git(repo, "remote", "add", "origin", str(remote))
    return cli.ActiveRecord(
        slot="slot-f",
        agent="agent-slot-f",
        task="task-slot-f",
        purpose="ttl slot wiring fixture",
        slot_type="agent",
        machine="testhost",
        generation=1,
        created_at="2026-11-01T00:00:00+00:00",
        heartbeat_at="2026-11-10T00:00:00+00:00",
        heartbeat_ttl_seconds=3600,
        owner=None,
        coordinator_lease=coordinator,
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            cli.Checkout(
                name="repo",
                path=repo.relative_to(config.root).as_posix(),
                repository="repo",
                branch="feat/z",
                start_point="refs/remotes/origin/main",
                remote="origin",
                remote_url_sha256="0" * 64,
                landed_ref="refs/remotes/origin/main",
                head="1" * 40,
            ),
        ),
    )


def test_slot_teardown_rescues_then_removes_at_the_teardown_rung(tmp_path: Path) -> None:
    import datetime as dt
    import subprocess

    config = _config(tmp_path)
    remote = tmp_path / "remote.git"
    subprocess.run(["git", "init", "-q", "--bare", str(remote)], check=True)
    config = dataclasses.replace(
        config, salvage_push_remotes=(str(remote),)
    )
    repo = config.worktrees / "slot-f" / "repo"
    repo.mkdir(parents=True)
    _git(repo, "init", "-q")
    _git(repo, "-c", "user.name=fixture", "-c", "user.email=f@x.invalid",
         "commit", "-q", "--allow-empty", "-m", "base")
    _git(repo, "checkout", "-q", "-b", "feat/z")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    record = _slot_record(config, repo, remote)
    now = dt.datetime(2026, 11, 14, 12, 0, tzinfo=dt.timezone.utc)

    receipt = cli._execute_ttl_slot_teardown(
        config, record, now=now, thresholds=cli._ttl_thresholds(0, 86_400, 172_800, 259_200)
    )

    assert receipt["removed"] is True
    assert not (config.worktrees / "slot-f").exists()
    assert receipt["rescue"]["stage"] == "teardown"
    entries = {
        entry["branch"]: entry
        for checkout in receipt["rescue"]["checkouts"]
        for entry in checkout["rescued"]
    }
    assert entries["feat/z"]["pushed"] is True
    assert _remote_ref(remote, entries["feat/z"]["rescue_ref"])


def test_slot_teardown_refuses_before_the_teardown_rung(tmp_path: Path) -> None:
    import datetime as dt

    config = _config(tmp_path)
    record = _slot_record(config, config.worktrees / "slot-f" / "repo", tmp_path / "r.git")
    now = dt.datetime(2026, 11, 11, 12, 0, tzinfo=dt.timezone.utc)  # warn rung
    with pytest.raises(cli.Refusal):
        cli._execute_ttl_slot_teardown(
            config, record, now=now,
            thresholds=cli._ttl_thresholds(0, 86_400, 172_800, 259_200),
        )


def test_command_hook_answers_json_and_failures_fall_back(tmp_path: Path) -> None:
    import json as json_module
    import sys

    good = cli._command_ttl_hook(
        f"{sys.executable} -c \"import json,sys; json.dump("
        "{'ref_names': {'feat/x': 'kept'}}, sys.stdout)\""
    )
    decision = cli._call_ttl_rescue_hook(
        good,
        {"slot": "s", "date": "20261114", "branches": ["feat/x"], "worktrees": []},
    )
    assert decision == {"ref_names": {"feat/x": "kept"}}
    bad = cli._command_ttl_hook(f"{sys.executable} -c \"raise SystemExit(3)\"")
    assert (
        cli._call_ttl_rescue_hook(
            bad, {"slot": "s", "date": "20261114", "branches": [], "worktrees": []}
        )
        == {}
    )
    assert json_module.dumps(decision)


def test_cmd_ttl_teardown_rescues_lock_free_then_commits_under_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    import argparse
    import contextlib
    import datetime as dt

    config = _config(tmp_path)
    record = dataclasses.replace(
        _slot_record(config, config.worktrees / "slot-f" / "repo", tmp_path / "r.git"),
        generation=7,
    )
    state = cli.ActiveState(machine="testhost", revision=7, slots=(record,))
    order: list[str] = []

    monkeypatch.setattr(cli, "_load_config", lambda *_args: config)
    monkeypatch.setattr(cli, "_load_active_snapshot", lambda *_args, **_kw: state)
    monkeypatch.setattr(cli, "_load_active", lambda *_args, **_kw: state)
    monkeypatch.setattr(
        cli, "_load_archive",
        lambda *_args, **_kw: cli.ArchiveState(machine="testhost", revision=1, records=()),
    )
    monkeypatch.setattr(cli, "_refuse_partial_state", lambda *_args, **_kw: None)
    monkeypatch.setattr(cli, "_assert_no_journal", lambda *_args, **_kw: None)

    def rescue(*_args: object, **_kwargs: object) -> cli._TtlSlotRescueReceipt:
        order.append("rescue")
        return {
            "slot": "slot-f", "stage": "teardown",
            "expired_at": "2026-11-10T01:00:00+00:00",
            "teardown_at": "2026-11-13T01:00:00+00:00", "checkouts": [],
        }

    monkeypatch.setattr(cli, "_execute_ttl_slot_rescue", rescue)

    @contextlib.contextmanager
    def locks(*_args: object, **_kwargs: object) -> Iterator[None]:
        order.append("locks")
        yield

    monkeypatch.setattr(cli, "_mutation_locks", locks)
    archived: list[dict[str, object]] = []

    def append_archive(
        _config: cli.Config, archive: cli.ArchiveState,
        entry: dict[str, object], **_kw: object,
    ) -> cli.ArchiveState:
        archived.append(entry)
        return archive

    monkeypatch.setattr(cli, "_append_archive_once", append_archive)
    written: list[cli.ActiveState] = []

    def write_state(
        _config: cli.Config, new_state: cli.ActiveState, **_kw: object
    ) -> dict[str, object]:
        written.append(new_state)
        return {}

    monkeypatch.setattr(cli, "_write_active_state", write_state)
    slot_dir = config.worktrees / "slot-f"
    slot_dir.mkdir(parents=True, exist_ok=True)

    # #2725 chain: the generation ttl-report prints is the pin teardown
    # accepts; a stale pin refuses before any rescue.
    now = dt.datetime(2026, 11, 14, tzinfo=dt.timezone.utc)
    reported = cli._ttl_report_rows(
        config, state, now, cli._ttl_thresholds(0, 86_400, 172_800, 259_200)
    )[0]["generation"]
    assert reported == 7

    def teardown_args(expected_generation: int) -> argparse.Namespace:
        return argparse.Namespace(
            project_root=None, machine=None, slot="slot-f",
            expected_generation=expected_generation,
            now=now.isoformat(),
            rescue_hook_command=None, warn_after_seconds=0,
            alarm_after_seconds=86_400, stop_after_seconds=172_800,
            teardown_after_seconds=259_200, wait_lock=0.0,
        )

    with pytest.raises(cli.Refusal, match="does not match --expected-generation"):
        cli._cmd_ttl_teardown(teardown_args(reported - 1))
    assert order == []
    result = cli._cmd_ttl_teardown(teardown_args(reported))

    assert result == 0, capsys.readouterr().err
    assert order == ["rescue", "locks"]  # slow work first, locks only for the commit
    assert archived and archived[0]["mode"] == "remove"
    assert written and written[0].slots == ()
    assert not slot_dir.exists()


def test_teardown_refuses_a_path_that_is_no_checkout(tmp_path: Path) -> None:
    plain = tmp_path / "plain"
    plain.mkdir()
    with pytest.raises(cli.Refusal):
        cli._execute_ttl_teardown(
            plain, slot="slot-e", date_str="20261114", remote="origin",
            bundle_path=tmp_path / "bundles" / "slot-e.bundle",
        )
    assert plain.exists()


def test_slot_teardown_default_config_bundles_locally(tmp_path: Path) -> None:
    import datetime as dt
    import subprocess

    config = _config(tmp_path)
    assert config.salvage_push_remotes == ()
    remote = tmp_path / "remote.git"
    subprocess.run(["git", "init", "-q", "--bare", str(remote)], check=True)
    repo = config.worktrees / "slot-f" / "repo"
    repo.mkdir(parents=True)
    _git(repo, "init", "-q")
    _git(repo, "-c", "user.name=fixture", "-c", "user.email=f@x.invalid",
         "commit", "-q", "--allow-empty", "-m", "base")
    _git(repo, "checkout", "-q", "-b", "feat/z")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    record = _slot_record(config, repo, remote)
    now = dt.datetime(2026, 11, 14, 12, 0, tzinfo=dt.timezone.utc)

    receipt = cli._execute_ttl_slot_teardown(
        config, record, now=now, thresholds=cli._ttl_thresholds(0, 86_400, 172_800, 259_200)
    )

    assert receipt["removed"] is True
    assert not (config.worktrees / "slot-f").exists()
    bundle = receipt["rescue"]["checkouts"][0]["bundle"]
    assert bundle is not None
    bundle_path = Path(str(bundle))
    assert bundle_path.is_file()
    assert "-1-20261114" in bundle_path.name
    listed = subprocess.run(
        ["git", "bundle", "list-heads", str(bundle_path)],
        check=True, capture_output=True, text=True,
    ).stdout
    assert listed.strip()
    refs = subprocess.run(
        ["git", f"--git-dir={remote}", "for-each-ref", "--format=%(refname)"],
        check=True, capture_output=True, text=True,
    ).stdout
    assert "refs/rescue/" not in refs


def test_slot_rescue_refuses_colliding_bundle_stems(tmp_path: Path) -> None:
    import datetime as dt

    config = _config(tmp_path)
    remote = tmp_path / "remote.git"
    import subprocess

    subprocess.run(["git", "init", "-q", "--bare", str(remote)], check=True)
    repo = config.worktrees / "slot-f" / "repo"
    repo.mkdir(parents=True)
    _git(repo, "init", "-q")
    _git(repo, "-c", "user.name=fixture", "-c", "user.email=f@x.invalid",
         "commit", "-q", "--allow-empty", "-m", "base")
    record = _slot_record(config, repo, remote)
    first, second = record.checkouts[0], record.checkouts[0]
    record = dataclasses.replace(
        record,
        checkouts=(
            dataclasses.replace(first, name="a/b"),
            dataclasses.replace(second, name="a-b"),
        ),
    )
    now = dt.datetime(2026, 11, 14, 12, 0, tzinfo=dt.timezone.utc)

    with pytest.raises(cli.Refusal, match="share the bundle name stem"):
        cli._execute_ttl_slot_rescue(
            config, record, now=now,
            thresholds=cli._ttl_thresholds(0, 86_400, 172_800, 259_200),
        )
