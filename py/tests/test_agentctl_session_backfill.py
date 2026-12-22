"""#2731: stop-time native-session capture and the archived back-fill report."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path

import pytest

from agentctl import agent
from agentctl.subagents import (
    _archived_store_candidates,
    _mirror_headless_native_session,
    _set_observed_native_session,
)
from .test_herdr_subagents import setup


def _null_recorded_session(manager: object, name: str = "worker") -> Path:
    path = Path(str(manager.registry)) / "agents" / name / "agent.json"  # type: ignore[attr-defined]
    document = json.loads(path.read_text(encoding="utf-8"))
    document["native_session"] = None
    document["session_agent"] = None
    document["session_value"] = None
    document["goal_session_id"] = None
    document["resume"] = None
    if isinstance(document.get("launch_spec"), dict):
        document["launch_spec"]["native_session"] = None
    path.write_text(json.dumps(document), encoding="utf-8")
    return path


def test_stop_recovers_a_pane_reported_session_missing_since_start(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    session = manager.get("worker").session_value
    assert session is not None
    _null_recorded_session(manager)
    stopped = manager.stop("worker")
    assert "native_session_warning" not in stopped
    archived = json.loads((Path(str(stopped["archive"])) / "agent.json").read_text(encoding="utf-8"))
    assert archived["native_session"]["value"] == session
    assert archived["native_session"]["source"] == "observed"
    assert archived["session_value"] == session
    assert archived["launch_spec"]["native_session"]["value"] == session


def test_stop_without_any_session_report_warns_and_archives_null(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _null_recorded_session(manager)
    record = manager.get("worker")
    assert record.pane_id is not None
    from dataclasses import replace

    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], session_agent=None, session_value=None,
    )
    stopped = manager.stop("worker")
    assert stopped["native_session_warning"] == (
        "native conversation of worker is unknown: no session was "
        "captured before archival"
    )
    archived = json.loads((Path(str(stopped["archive"])) / "agent.json").read_text(encoding="utf-8"))
    assert archived["native_session"] is None


def test_set_observed_never_replaces_a_recorded_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.native_session is not None
    recorded = record.native_session["value"]
    assert _set_observed_native_session(record, "another-session") is False
    assert record.native_session["value"] == recorded
    assert _mirror_headless_native_session(record) is True


def _archived_sessionless(manager: object, tmp_path: Path) -> Path:
    manager.start("worker", cwd=str(tmp_path))  # type: ignore[attr-defined]
    stopped = manager.stop("worker")  # type: ignore[attr-defined]
    path = Path(str(stopped["archive"])) / "agent.json"
    document = json.loads(path.read_text(encoding="utf-8"))
    document["native_session"] = None
    document["session_agent"] = None
    document["session_value"] = None
    document["goal_session_id"] = None
    document["resume"] = None
    if isinstance(document.get("launch_spec"), dict):
        document["launch_spec"]["native_session"] = None
    path.write_text(json.dumps(document), encoding="utf-8")
    return path


def _codex_rollout(root: Path, session: str, cwd: Path, timestamp: str | None = None) -> None:
    directory = root / "sessions" / "2026" / "01" / "01"
    directory.mkdir(parents=True, exist_ok=True)
    payload: dict[str, object] = {"id": session, "cwd": str(cwd)}
    entry: dict[str, object] = {"type": "session_meta", "payload": payload}
    if timestamp is not None:
        payload["timestamp"] = timestamp
        entry["timestamp"] = timestamp
    (directory / f"rollout-2026-01-01T00-00-00-{session}.jsonl").write_text(
        json.dumps(entry) + "\n",
        encoding="utf-8",
    )


def test_backfill_reports_fingerprints_and_applies_only_exactly_one(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    archived_path = _archived_sessionless(manager, tmp_path)
    session = "11111111-1111-1111-1111-111111111111"
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, session, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    before = archived_path.read_bytes()
    report = manager.archived_native_session_backfill()
    assert archived_path.read_bytes() == before, "report must write nothing"
    row = report["archived_native_sessions"][0]  # type: ignore[index]
    assert row["status"] == "exactly-one"
    assert str(row["session_fingerprint"]).startswith("11111111…")
    assert "session_id" not in row
    assert session not in json.dumps(report)
    assert "token" not in json.dumps(report)
    full = manager.archived_native_session_backfill(show_full=True)
    assert full["archived_native_sessions"][0]["session_id"] == session  # type: ignore[index]
    applied = manager.archived_native_session_backfill(apply=True)
    assert applied["applied"] == 1
    filled = json.loads(archived_path.read_text(encoding="utf-8"))
    assert filled["native_session"]["value"] == session
    assert filled["launch_spec"]["native_session"]["value"] == session


def test_backfill_refuses_ambiguous_matches_under_apply(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    archived_path = _archived_sessionless(manager, tmp_path)
    codex_home = tmp_path / "codex-home"
    for session in (
        "11111111-1111-1111-1111-111111111111",
        "22222222-2222-2222-2222-222222222222",
    ):
        _codex_rollout(codex_home, session, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    before = archived_path.read_bytes()
    report = manager.archived_native_session_backfill(apply=True)
    assert report["archived_native_sessions"][0]["status"] == "ambiguous"  # type: ignore[index]
    assert report["applied"] == 0
    assert archived_path.read_bytes() == before


def test_stop_duplicate_capture_clears_every_copy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    owner_session = manager.get("worker").session_value
    assert owner_session is not None
    manager.start("second", cwd=str(tmp_path))
    _null_recorded_session(manager, "second")
    from dataclasses import replace

    record = manager.get("second")
    assert record.pane_id is not None
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id],
        session_agent="codex", session_value=owner_session,
    )
    stopped = manager.stop("second")
    assert "already bound" in str(stopped["native_session_warning"])
    archived = json.loads((Path(str(stopped["archive"])) / "agent.json").read_text(encoding="utf-8"))
    assert archived["native_session"] is None
    assert archived["session_agent"] is None
    assert archived["session_value"] is None
    assert archived["launch_spec"]["native_session"] is None
    assert "already bound" in archived["native_session_unknown"]["reason"]
    assert manager.get("worker").session_value == owner_session


def test_backfill_refuses_a_later_generations_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    archived_path = _archived_sessionless(manager, tmp_path)
    manager.start("worker", cwd=str(tmp_path))
    live_session = manager.get("worker").session_value
    assert live_session is not None
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, live_session, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    before = archived_path.read_bytes()
    report = manager.archived_native_session_backfill(apply=True)
    row = report["archived_native_sessions"][0]  # type: ignore[index]
    assert row["status"] == "none"
    assert row["candidate_count"] == 0
    assert report["applied"] == 0
    assert archived_path.read_bytes() == before


def test_backfill_refuses_a_session_claimed_by_two_rows(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    first_path = _archived_sessionless(manager, tmp_path)
    second_path = _archived_sessionless(manager, tmp_path)
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, "11111111-1111-1111-1111-111111111111", tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    report = manager.archived_native_session_backfill(apply=True)
    assert report["applied"] == 0
    rows = report["archived_native_sessions"]
    assert isinstance(rows, list)
    for row in rows:
        assert isinstance(row, dict)
        assert row["status"] == "ambiguous"
        assert row["contested"] is True
    for path in (first_path, second_path):
        assert json.loads(path.read_text(encoding="utf-8"))["native_session"] is None


def test_backfill_refuses_a_session_started_after_the_lifetime(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from datetime import datetime, timezone

    manager, _fake = setup(tmp_path, monkeypatch)
    archived_path = _archived_sessionless(manager, tmp_path)
    document = json.loads(archived_path.read_text(encoding="utf-8"))
    created = float(document["created_at"])
    (archived_path.parent / "output.json").write_text(
        json.dumps({"text": "", "captured_at": created + 5, "pane_id": "w1:p1"}),
        encoding="utf-8",
    )
    stamp = datetime.fromtimestamp(created + 100_000, tz=timezone.utc).isoformat()
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, "11111111-1111-1111-1111-111111111111", tmp_path, stamp)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    report = manager.archived_native_session_backfill(apply=True)
    assert report["archived_native_sessions"][0]["status"] == "none"  # type: ignore[index]
    assert report["applied"] == 0


def test_backfill_spec_only_binding_blocks_its_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # An archive bound only through its launch spec still owns its session.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    session = manager.get("worker").session_value
    assert session is not None
    stopped = manager.stop("worker")
    spec_path = Path(str(stopped["archive"])) / "agent.json"
    document = json.loads(spec_path.read_text(encoding="utf-8"))
    document["native_session"] = None
    document["session_agent"] = None
    document["session_value"] = None
    spec_path.write_text(json.dumps(document), encoding="utf-8")
    archived_path = _archived_sessionless(manager, tmp_path)
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, session, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    report = manager.archived_native_session_backfill(apply=True)
    rows = report["archived_native_sessions"]
    assert isinstance(rows, list) and len(rows) == 1
    assert isinstance(rows[0], dict) and rows[0]["status"] == "none"
    assert report["applied"] == 0
    assert json.loads(archived_path.read_text(encoding="utf-8"))["native_session"] is None


def test_muse_store_match_uses_structured_cwd_not_a_prompt_mention(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.harness = "muse"
    record.native_session = None
    record.session_agent = None
    record.session_value = None
    record.resume = None
    record.goal_session_id = None
    record.set_launch_spec(None)
    data = tmp_path / "data"
    quoted = data / "muse" / "sessions" / "2026" / "01" / "01" / "22222222-2222-2222-2222-222222222222"
    quoted.mkdir(parents=True)
    (quoted / "session.jsonl").write_text(
        json.dumps({"cwd": "/other", "text": f"working in {tmp_path} today"}) + "\n",
        encoding="utf-8",
    )
    monkeypatch.setenv("XDG_DATA_HOME", str(data))
    assert _archived_store_candidates(record, record.created_at + 60) == []
    exact = data / "muse" / "sessions" / "2026" / "01" / "01" / "11111111-1111-1111-1111-111111111111"
    exact.mkdir(parents=True)
    (exact / "session.jsonl").write_text(
        json.dumps({"record_json": json.dumps({"cwd": str(tmp_path)})}) + "\n",
        encoding="utf-8",
    )
    assert _archived_store_candidates(record, record.created_at + 60) == [
        "11111111-1111-1111-1111-111111111111",
    ]


def test_asserted_spec_session_keeps_its_source_at_stop(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.native_session = None
    record.session_agent = None
    record.session_value = None
    spec = dict(record.launch_spec or {})
    spec["native_session"] = {"agent": "codex", "value": "asserted-session", "source": "asserted"}
    record.set_launch_spec(spec)
    assert manager._last_chance_native_session(record, None) is None
    # The call above fills native_session in place. Mypy keeps the None
    # narrowing from the setup across that mutation, so reading the
    # record through a fresh name is what lets it see the field again.
    captured = record
    assert captured.native_session == {
        "schema": "agentctl-native-session/v1", "agent": "codex",
        "value": "asserted-session", "source": "asserted"}
    assert captured.session_value is None


def _row(report: dict[str, object], name: str) -> dict[str, object]:
    rows = report["archived_native_sessions"]
    assert isinstance(rows, list)
    return next(row for row in rows if isinstance(row, dict) and row["name"] == name)


def _private_directory(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    path.chmod(0o700)
    return path


def _clone_archive(
    source: Path, name: str, token: str, changes: dict[str, object],
) -> Path:
    document = json.loads((source / "agent.json").read_text(encoding="utf-8"))
    document.update({"name": name, "token": token, **changes})
    directory = _private_directory(source.parent / f"{name}-{token}")
    agent._atomic_json(str(directory / "agent.json"), document)
    return directory


def test_backfill_scans_past_the_manifest_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from datetime import datetime, timezone

    manager, _fake = setup(tmp_path, monkeypatch)
    archived_path = _archived_sessionless(manager, tmp_path)
    created = float(json.loads(archived_path.read_text(encoding="utf-8"))["created_at"])
    stamp = datetime.fromtimestamp(created, tz=timezone.utc).isoformat()
    codex_home = tmp_path / "codex-home"
    sessions = codex_home / "sessions" / "2026" / "01" / "01"
    for session in (
        "11111111-1111-1111-1111-111111111111",
        "22222222-2222-2222-2222-222222222222",
    ):
        _codex_rollout(codex_home, session, tmp_path, stamp)
        path = sessions / f"rollout-2026-01-01T00-00-00-{session}.jsonl"
        os.utime(path, (created - 10_000, created - 10_000))
    for index in range(520):
        path = sessions / f"rollout-2026-01-01T00-00-00-filler{index}.jsonl"
        path.write_text(json.dumps({
            "type": "session_meta", "timestamp": stamp,
            "payload": {"id": f"filler-{index}", "cwd": "/other", "timestamp": stamp},
        }) + "\n", encoding="utf-8")
        os.utime(path, (created + 10_000, created + 10_000))
    # A special file named like a rollout is never opened.
    os.mkfifo(sessions / "rollout-2026-01-01T00-00-00-fifo.jsonl")
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    before = archived_path.read_bytes()
    report = manager.archived_native_session_backfill(apply=True)
    row = _row(report, "worker")
    assert row["candidate_count"] == 2
    assert row["status"] == "ambiguous"
    assert report["applied"] == 0
    assert archived_path.read_bytes() == before


def test_backfill_and_stop_refuse_a_pending_revive_claim(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from dataclasses import replace

    manager, fake = setup(tmp_path, monkeypatch)
    archived_path = _archived_sessionless(manager, tmp_path)
    session = "11111111-1111-1111-1111-111111111111"
    headless = _clone_archive(archived_path.parent, "headless", "headless-token", {
        "mode": "headless", "headless": {"session": session},
    })
    manager.start("second", cwd=str(tmp_path))
    _null_recorded_session(manager, "second")
    old = _clone_archive(archived_path.parent, "pending", "pending-old", {})
    old_document = json.loads((old / "agent.json").read_text(encoding="utf-8"))
    revives = _private_directory(manager.registry / ".revives")
    candidate = _private_directory(_private_directory(revives / "pending-old") / "new")
    staged = dict(old_document, token="pending-new", lifecycle="running",
                  session_agent="codex", session_value=session, resume=None,
                  goal_session_id=None,
                  native_session={"schema": "agentctl-native-session/v1",
                                  "agent": "codex", "value": session,
                                  "source": "observed"})
    if isinstance(staged.get("launch_spec"), dict):
        staged["launch_spec"] = dict(staged["launch_spec"], native_session={
            "agent": "codex", "value": session, "source": "observed"})
    agent._atomic_json(str(candidate / "agent.json"), staged)
    digest = hashlib.sha256((old / "agent.json").read_bytes()).hexdigest()
    agent._atomic_json(str(revives / "pending-old.json"), {
        "schema": "agentctl-revive/v1", "name": "pending",
        "old_token": "pending-old", "new_token": "pending-new",
        "phase": "launching", "started_at": 0.0,
        "old_directory_device": old.stat().st_dev,
        "old_directory_inode": old.stat().st_ino,
        "new_directory_device": candidate.stat().st_dev,
        "new_directory_inode": candidate.stat().st_ino,
        "old_record_sha256": digest, "stopped_record_sha256": digest,
        "ready_record_sha256": None,
        "proof": {
            "kind": "missing", "pane_id": old_document["pane_id"],
            "tab_id": old_document["tab_id"],
            "workspace_id": old_document["workspace_id"],
            "cwd": old_document["cwd"], "terminal_id": None,
            "reported_agent": None, "reported_session_agent": None,
            "reported_session_value": None, "shell": None,
            "shell_executable": None,
        },
    })
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, session, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    before = archived_path.read_bytes()
    report = manager.archived_native_session_backfill(apply=True)
    for name in ("worker", "headless"):
        assert _row(report, name)["status"] == "none"
        assert _row(report, name)["candidate_count"] == 0
    assert report["applied"] == 0
    assert archived_path.read_bytes() == before
    assert json.loads((headless / "agent.json").read_text())["native_session"] is None
    # The same claim binds the Python stop duplicate guard.
    record = manager.get("second")
    assert record.pane_id is not None
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], session_agent="codex", session_value=session)
    stopped = manager.stop("second")
    assert "already bound" in str(stopped["native_session_warning"])
    archived = json.loads(
        (Path(str(stopped["archive"])) / "agent.json").read_text(encoding="utf-8"))
    assert archived["native_session"] is None
    assert archived["session_value"] is None
    assert archived["launch_spec"]["native_session"] is None


def test_exact_byte_dead_retirements_and_stale_report_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl.errors import HerdrUnavailable
    from .test_agentctl_adopt import adopt, setup_foreign

    session = "11111111-1111-1111-1111-111111111111"
    # Dead native, previous boot and a missing pane.
    native_root = tmp_path / "native"
    native_root.mkdir()
    manager, fake = setup(native_root, monkeypatch)
    manager.start("worker", cwd=str(native_root))
    record = manager.get("worker")
    assert record.pane_id is not None and record.harness_anchor is not None
    object.__setattr__(
        record.harness_anchor, "boot_id", "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
    manager._save(record)
    _null_recorded_session(manager)
    pane = record.pane_id
    fake.presentations = [item for item in fake.presentations if item.pane_id != pane]
    real_info = fake.pane_info

    def info(pane_id: str) -> object:
        if pane_id == pane:
            raise HerdrUnavailable('pane get: {"error":{"code":"pane_not_found"}}')
        return real_info(pane_id)

    monkeypatch.setattr(fake, "pane_info", info)
    path = manager._directory("worker") / "agent.json"
    raw = path.read_bytes()
    stopped = manager.stop(
        "worker", expected_token=record.token, retire_dead_native=True,
        expected_record_sha256=hashlib.sha256(raw).hexdigest())
    assert (Path(str(stopped["archive"])) / "agent.json").read_bytes() == raw
    assert "native_session_warning" not in stopped
    # The later explicit back-fill may repair a dead archive.
    codex_home = native_root / "codex-home"
    _codex_rollout(codex_home, session, native_root)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    assert manager.archived_native_session_backfill(apply=True)["applied"] == 1

    # Dead adoption.
    foreign_root = tmp_path / "foreign"
    foreign_root.mkdir()
    sessions, foreign_fake, foreign_pane = setup_foreign(
        foreign_root, monkeypatch, native_session=False)
    adopt(sessions, foreign_pane, foreign_root)
    monkeypatch.setattr(
        foreign_fake, "process_liveness", lambda _identity: "dead", raising=False)
    foreign = sessions.get("foreign")
    path = sessions.registry / "agents" / "foreign" / "agent.json"
    raw = path.read_bytes()
    stopped = sessions.stop(
        "foreign", retire_dead_adoption=True, expected_token=foreign.token,
        expected_record_sha256=hashlib.sha256(raw).hexdigest())
    assert (Path(str(stopped["archive"])) / "agent.json").read_bytes() == raw
    assert "native_session_warning" not in stopped

    # A stale archive is reported, never applied.
    stale_root = tmp_path / "stale"
    stale_root.mkdir()
    manager, _fake = setup(stale_root, monkeypatch)
    archived_path = _archived_sessionless(manager, stale_root)
    raw = archived_path.read_bytes()
    stale = archived_path.parent.parent / f"worker-stale-{hashlib.sha256(raw).hexdigest()}"
    archived_path.parent.rename(stale)
    codex_home = stale_root / "codex-home"
    _codex_rollout(codex_home, session, stale_root)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    report = manager.archived_native_session_backfill(apply=True)
    row = _row(report, "worker")
    assert row["status"] == "exactly-one"
    assert row["appliable"] is False
    assert row["not_appliable_reason"] == "stale-registration"
    assert report["applied"] == 0
    assert (stale / "agent.json").read_bytes() == raw


def test_unknown_and_turn_runner_rows_get_no_inferred_apply(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    probe = manager.get("worker")
    probe.native_session = None
    probe.harness = "unknown"
    assert manager._last_chance_native_session(probe, None) is None
    probe.harness = "codex"
    probe.adapter = "turn-runner"
    assert manager._last_chance_native_session(probe, None) is None
    stopped = manager.stop("worker")
    archive = Path(str(stopped["archive"]))
    archived_path = archive / "agent.json"
    document = json.loads(archived_path.read_text(encoding="utf-8"))
    document.update({"native_session": None, "session_agent": None,
                     "session_value": None, "adapter": "turn-runner"})
    if isinstance(document.get("launch_spec"), dict):
        document["launch_spec"]["native_session"] = None
    archived_path.write_text(json.dumps(document), encoding="utf-8")
    unknown = _clone_archive(archive, "unknown", "unknown-token", {
        "adapter": "herdr-foreign", "harness": "unknown", "launch_spec": None})
    recorded = _clone_archive(archive, "recorded", "recorded-token", {
        "native_session": {"schema": "agentctl-native-session/v1", "agent": "codex",
                           "value": "already-recorded", "source": "observed"}})
    codex_home = tmp_path / "codex-home"
    _codex_rollout(codex_home, "11111111-1111-1111-1111-111111111111", tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    before = archived_path.read_bytes()
    recorded_before = (recorded / "agent.json").read_bytes()
    report = manager.archived_native_session_backfill(apply=True)
    turn = _row(report, "worker")
    assert turn["status"] == "exactly-one"
    assert turn["appliable"] is False
    assert turn["not_appliable_reason"] == "turn-runner"
    assert _row(report, "unknown")["status"] == "none"
    assert _row(report, "unknown")["candidate_count"] == 0
    assert report["applied"] == 0
    assert archived_path.read_bytes() == before
    assert (recorded / "agent.json").read_bytes() == recorded_before
    assert json.loads((unknown / "agent.json").read_text())["native_session"] is None


def test_agy_stop_warning_without_held_file_capture(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Python has no held-file capture: agy archives null with a warning.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.harness = "agy"
    record.native_session = None
    record.session_agent = None
    record.session_value = None
    spec = dict(record.launch_spec or {})
    spec["native_session"] = None
    spec["harness"] = "agy"
    record.set_launch_spec(spec)
    warning = manager._last_chance_native_session(record, None)
    assert warning is not None and "unknown" in warning
    assert record.native_session is None


_X = "11111111-1111-1111-1111-111111111111"
_Y = "22222222-2222-2222-2222-222222222222"
_Z = "33333333-3333-3333-3333-333333333333"
_W = "44444444-4444-4444-4444-444444444444"


def test_goal_only_record_wins_over_the_store_but_never_selects_a_revive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl.errors import AgentDeliveryError
    from agentctl.revive import _conversation, _planned_native_session

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    document = json.loads(path.read_text())
    document["goal_session_id"] = _X
    path.write_text(json.dumps(document))
    home = tmp_path / "codex-home"
    _codex_rollout(home, _Y, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(home))
    report = manager.archived_native_session_backfill(apply=True)
    assert report["applied"] == 1
    filled = json.loads(path.read_text())
    # The goal session, asserted, never the store neighbour.
    assert filled["native_session"]["value"] == _X
    assert filled["native_session"]["source"] == "asserted"
    assert filled["session_value"] is None
    from agentctl.subagents import AgentRecord

    archived = AgentRecord.load(path, "worker")
    archived.native_session = None
    spec = dict(archived.launch_spec or {})
    spec["native_session"] = None
    archived.set_launch_spec(spec)
    # Back-fill is the explicit archive action that filled it above;
    # #1603 selection is unchanged, so a goal alone selects no revive
    # and a spec naming another conversation is refused by field.
    with pytest.raises(AgentDeliveryError, match="no usable native conversation"):
        _conversation(archived)
    spec["native_session"] = {"agent": "codex", "value": _Y, "source": "observed"}
    archived.set_launch_spec(spec)
    with pytest.raises(AgentDeliveryError, match="goal_session_id") as refused:
        _planned_native_session(archived)
    assert _X in str(refused.value) and _Y in str(refused.value)


def test_headless_session_is_in_the_one_census_by_field(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2731 on #1603: the wrapper session is the landed census's last
    # selector, so ownership, disagreement and provider-aware clearing
    # name it; an interactive revive never selects it.
    from agentctl.errors import AgentDeliveryError
    from agentctl.revive import _planned_native_session
    from agentctl.subagents import (
        ManagedAgents, _clear_session_selectors_naming, _native_session,
        _recorded_session_selectors, _refuse_native_session_disagreement,
        _session_bindings,
    )

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.native_session = None
    record.session_agent = record.session_value = None
    record.resume = record.goal_session_id = None
    spec = dict(record.launch_spec or {})
    spec["native_session"] = None
    record.set_launch_spec(spec)
    record._unknown["headless"] = {
        "schema": "agentctl-headless/v1", "harness": "codex", "session": _X}
    # A stray key on an interactive adapter counts for nothing.
    assert _recorded_session_selectors(record) == []
    record.adapter, record.mode, record.backend = "harness-wrapper", "headless", "none"
    assert _recorded_session_selectors(record) == [("headless.session", _X)]
    assert _session_bindings(record) == [_X]
    # The Rust census's validity, exactly: a hyphenated UUID in
    # either case counts; anything else binds and disputes nothing.
    headless = record._unknown["headless"]
    assert isinstance(headless, dict)
    upper = "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA"
    headless["session"] = upper
    assert _recorded_session_selectors(record) == [("headless.session", upper)]
    for invalid in ("not-a-uuid", _X.replace("-", ""), "{" + _X + "}",
                    "gggggggg-gggg-gggg-gggg-gggggggggggg", _X + "0", ""):
        headless["session"] = invalid
        assert _recorded_session_selectors(record) == [], invalid
        assert _session_bindings(record) == [], invalid
    headless["session"] = _X
    assert ManagedAgents._record_binds_session(record, "codex", _X)
    assert not ManagedAgents._record_binds_session(record, "claude", _X)
    record.goal_session_id = _Y
    with pytest.raises(AgentDeliveryError) as refused:
        _refuse_native_session_disagreement(record)
    assert f"headless.session is {_X!r}" in str(refused.value)
    assert f"goal_session_id is {_Y!r}" in str(refused.value)
    assert "live interactive" in str(refused.value)
    record.goal_session_id = None
    record.native_session = _native_session("codex", _Z, "observed")
    with pytest.raises(AgentDeliveryError) as planned:
        _planned_native_session(record)
    assert f"headless.session is {_X!r}" in str(planned.value)
    # Another provider's same string is not this clearing's to erase,
    # and an unrelated selector stays.
    record.goal_session_id = _Y
    _clear_session_selectors_naming(record, "claude", _X)
    assert ("headless.session", _X) in _recorded_session_selectors(record)
    _clear_session_selectors_naming(record, "codex", _X)
    assert _recorded_session_selectors(record) == [
        ("native_session", _Z), ("goal_session_id", _Y)]


def test_public_revive_stops_a_wrapper_without_naming_its_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2731: the census names headless.session when a disagreement
    # check reads it, but the named-record revive itself stops a
    # wrapper at load, sole or dissenting, and names no session.
    from agentctl.errors import AgentDeliveryError

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = _null_recorded_session(manager)
    document = json.loads(path.read_text())
    document.update({"adapter": "harness-wrapper", "mode": "headless",
                     "backend": "none",
                     "headless": {"schema": "agentctl-headless/v1",
                                  "harness": "codex", "session": _X}})
    for goal in (None, _Y):
        document["goal_session_id"] = goal
        path.write_text(json.dumps(document))
        with pytest.raises(AgentDeliveryError) as refused:
            manager.revive("worker")
        assert "unsupported runtime adapter" in str(refused.value)
        assert "headless.session" not in str(refused.value)
        assert _X not in str(refused.value)


def test_a_slotted_wrapper_session_is_in_the_census_and_still_undrivable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3328 review: a slotted headless lane carries v2-slot so a Rust
    # build without headless slots refuses it instead of running it
    # unboxed. This edition drives no wrapper either way, but its scan
    # has to see the session, or it could hand that conversation to
    # another lane. The recorded configuration root rides along and is
    # validated like the other absolute slot paths.
    from agentctl.errors import AgentDeliveryError
    from agentctl.subagents import (
        AgentRecord, ManagedAgents, _configuration_root_for_record,
        _recorded_session_selectors, _session_bindings,
    )

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = _null_recorded_session(manager)
    document = json.loads(path.read_text())
    slot = tmp_path / "worktrees" / "slots" / "lane1"
    document.update({
        "adapter": "harness-wrapper", "mode": "headless", "backend": "none",
        "cwd": str(slot), "slot": "lane1", "slot_project": str(tmp_path),
        "slot_isolation": "cgroup", "slot_path": str(slot),
        "configuration_root": str(tmp_path),
        "headless": {"schema": "agentctl-headless/v2-slot",
                     "harness": "codex", "session": _X}})
    path.write_text(json.dumps(document))

    scanned = AgentRecord._load_for_scan(path, "worker")
    assert _recorded_session_selectors(scanned) == [("headless.session", _X)]
    assert _session_bindings(scanned) == [_X]
    assert ManagedAgents._record_binds_session(scanned, "codex", _X)
    assert scanned.configuration_root == str(tmp_path)
    assert _configuration_root_for_record(scanned, manager.registry) == tmp_path
    # Absent stays absent, and a relative root is no root at all.
    assert scanned.to_document()["configuration_root"] == str(tmp_path)
    scanned.configuration_root = None
    assert "configuration_root" not in scanned.to_document()
    assert _configuration_root_for_record(scanned, manager.registry) != slot

    # Driving it is still refused at the ordinary loader, before any
    # slot judgement, exactly as a v1 wrapper record is.
    with pytest.raises(AgentDeliveryError, match="unsupported runtime adapter"):
        manager.revive("worker")
    document["configuration_root"] = "relative/project"
    path.write_text(json.dumps(document))
    with pytest.raises(AgentDeliveryError, match="invalid configuration_root"):
        AgentRecord._load_for_scan(path, "worker")


def test_v2_goal_binds_and_stays_readable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from .test_herdr_subagents import _nested_v2_record

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    nested = _nested_v2_record(json.loads(path.read_text()))
    nested.update({"name": "nested", "token": "nested-token", "goal_session_id": _X})
    directory = _private_directory(path.parent.parent / "nested-nested-token")
    agent._atomic_json(str(directory / "agent.json"), nested)
    home = tmp_path / "codex-home"
    _codex_rollout(home, _X, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(home))
    before = (directory / "agent.json").read_bytes()
    report = manager.archived_native_session_backfill(apply=True)
    assert _row(report, "worker")["status"] == "none"
    rows = report["archived_native_sessions"]
    assert isinstance(rows, list)
    assert all(not isinstance(row, dict) or row["name"] != "nested" for row in rows)
    assert report["applied"] == 0
    assert (directory / "agent.json").read_bytes() == before


def test_stop_record_forms_conflicts_and_duplicate_clearing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import copy as _copy

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = _null_recorded_session(manager)
    document = json.loads(path.read_text())
    document["resume"] = _X
    path.write_text(json.dumps(document))
    # The pane still reports the fake session: a warning, never both.
    stopped = manager.stop("worker")
    assert "different native conversation" in str(stopped["native_session_warning"])
    archived = json.loads((Path(str(stopped["archive"])) / "agent.json").read_text())
    assert archived["native_session"] is None and archived["resume"] == _X

    manager.start("second", cwd=str(tmp_path))
    base = manager.get("second")
    base.native_session = None
    base.session_agent = base.session_value = None
    base.resume = base.goal_session_id = None
    spec = dict(base.launch_spec or {})
    spec["native_session"] = None
    base.set_launch_spec(spec)
    for form, source in (("pair", "observed"), ("resume", "asserted"),
                         ("goal", "asserted")):
        record = _copy.deepcopy(base)
        if form == "pair":
            record.session_agent, record.session_value = "codex", _Y
        elif form == "resume":
            record.resume = _Y
        else:
            record.goal_session_id = _Y
        assert manager._last_chance_native_session(record, None) is None
        assert record.native_session is not None
        assert (record.native_session["value"], record.native_session["source"]) == (_Y, source)

    # A duplicate clears pair, goal, resume, spec, and native alike.
    _clone_archive(Path(str(stopped["archive"])), "owner", "owner-token", {
        "resume": None,
        "native_session": {"schema": "agentctl-native-session/v1", "agent": "codex",
                           "value": _Z, "source": "observed"}})
    record = _copy.deepcopy(base)
    record.session_agent, record.session_value = "codex", _Z
    record.resume = record.goal_session_id = _Z
    spec = dict(record.launch_spec or {})
    spec["native_session"] = {"agent": "codex", "value": _Z, "source": "observed"}
    record.set_launch_spec(spec)
    warning = manager._last_chance_native_session(record, None)
    assert warning is not None and "already bound" in warning
    cleared = record.to_document()
    assert [cleared[key] for key in
            ("native_session", "session_value", "resume", "goal_session_id")] == [None] * 4
    assert (record.launch_spec or {})["native_session"] is None

    # An unreadable live record, then an unreadable journal, each
    # refuse only the new fill or capture: forms present before it
    # stay, so the archive still binds its own session.
    broken = _private_directory(manager.registry / "agents" / "broken")
    agent._atomic_json(str(broken / "agent.json"), {"name": "broken"})
    record = _copy.deepcopy(base)
    record.session_agent, record.session_value = "codex", _W
    record.resume = record.goal_session_id = _W
    spec = dict(record.launch_spec or {})
    spec["native_session"] = {"agent": "codex", "value": _W, "source": "observed"}
    record.set_launch_spec(spec)
    before = record.to_document()
    warning = manager._last_chance_native_session(record, None)
    assert warning is not None and "cannot be read" in warning
    assert "recorded session was kept" in warning
    assert record.to_document() == before
    # A sessionless pane capture is refused whole, with the unknown note.
    record = _copy.deepcopy(base)
    assert record.pane_id is not None
    warning = manager._last_chance_native_session(record, _fake.infos[record.pane_id])
    assert warning is not None and "cannot be read" in warning
    assert record.native_session is None and record.session_value is None
    assert (record.launch_spec or {})["native_session"] is None
    assert "native_session_unknown" in record._unknown
    (broken / "agent.json").unlink()
    broken.rmdir()
    revives = _private_directory(manager.registry / ".revives")
    journal = revives / "bad.json"
    agent._atomic_json(str(journal), {})
    # A journal that is no journal, and one truncated mid-write:
    # its JSONDecodeError refuses the fill like any unreadable
    # claim, never escaping the guard as a traceback (#2731).
    for content in (b"{}", b'{"schema": "agentctl-revive/v1", "name":'):
        journal.write_bytes(content)
        record = _copy.deepcopy(base)
        record.adapter, record.mode, record.backend = "harness-wrapper", "headless", "none"
        record._unknown["headless"] = {
            "schema": "agentctl-headless/v1", "harness": "codex", "session": _W}
        before = record.to_document()
        warning = manager._last_chance_native_session(record, None)
        assert warning is not None and "cannot be read" in warning
        assert "recorded session was kept" in warning
        assert record.to_document() == before


def test_backfill_reads_real_wrapper_cloud_and_tmux_records(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from .test_herdr_subagents import _nested_v2_record

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    wrapper = {"adapter": "harness-wrapper", "mode": "headless", "backend": "none"}
    live_wrapper = _clone_archive(path.parent, "wrapper", "wrapper-token", {
        **wrapper,
        "headless": {"schema": "agentctl-headless/v1", "harness": "codex", "session": _X},
    })
    live_wrapper.rename(manager.registry / "agents" / "wrapper")
    mirrored = _clone_archive(path.parent, "mirrored", "mirrored-token", {
        **wrapper,
        "headless": {"schema": "agentctl-headless/v1", "harness": "codex", "session": _Y}})
    cloud = _clone_archive(path.parent, "cloud", "cloud-token", {
        "adapter": "agentcloud", "harness": "agentcloud", "launch_spec": None,
        "arguments": [], "agentcloud": {"verified": True},
        "session_agent": "agentcloud", "session_value": _Z})
    tmux = _clone_archive(path.parent, "tmux", "tmux-token", {
        "adapter": "tmux", "backend": "tmux", "goal_session_id": _W})
    nested = _nested_v2_record(json.loads(path.read_text()))
    nested.update({"name": "nested-tmux", "token": "nested-tmux-token"})
    launch = nested["launch"]
    assert isinstance(launch, dict)
    launch.update({"adapter": "tmux", "backend": "tmux"})
    directory = _private_directory(path.parent.parent / "nested-tmux-nested-tmux-token")
    agent._atomic_json(str(directory / "agent.json"), nested)
    home = tmp_path / "codex-home"
    _codex_rollout(home, _X, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(home))
    report = manager.archived_native_session_backfill(apply=True)
    # The wrapper owner blocks the interactive and nested-tmux rows.
    assert _row(report, "worker")["status"] == "none"
    assert _row(report, "nested-tmux")["status"] == "none"
    assert report["applied"] == 3, report
    for directory_path, session in ((mirrored, _Y), (cloud, _Z), (tmux, _W)):
        filled = json.loads((directory_path / "agent.json").read_text())
        assert filled["native_session"]["value"] == session


def test_claude_both_roots_and_payloadless_codex_rollout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl.subagents import _chat_project_name

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.native_session = None
    record.session_agent = record.session_value = None
    record.resume = record.goal_session_id = None
    spec = dict(record.launch_spec or {})
    spec["native_session"] = None
    record.set_launch_spec(spec)
    record.harness = "claude"
    for root, session in ((tmp_path / "config", _X), (tmp_path / "home" / ".claude", _Y)):
        project = root / "projects" / _chat_project_name(str(tmp_path))
        project.mkdir(parents=True)
        (project / f"{session}.jsonl").write_text(json.dumps({"cwd": str(tmp_path)}) + "\n")
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(tmp_path / "config"))
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    assert sorted(_archived_store_candidates(record, record.created_at + 60)) == [_X, _Y]
    record.harness = "codex"
    sessions = tmp_path / "codex-home" / "sessions"
    sessions.mkdir(parents=True)
    # No payload at all, at no dated depth: the Rust reader still reads it.
    (sessions / f"rollout-x-{_Z}.jsonl").write_text(
        json.dumps({"id": _Z}) + "\n" + json.dumps({"cwd": str(tmp_path)}) + "\n")
    monkeypatch.setenv("CODEX_HOME", str(tmp_path / "codex-home"))
    assert _archived_store_candidates(record, record.created_at + 60) == [_Z]


def _write_pending_revive(
    manager: object, old: Path, document: dict[str, object], staged: dict[str, object],
) -> str:
    """One digest-pinned pending journal for ``pending``, staged as given."""
    revives = _private_directory(Path(str(manager.registry)) / ".revives")  # type: ignore[attr-defined]
    candidate = _private_directory(_private_directory(revives / "pending-old") / "new")
    agent._atomic_json(str(candidate / "agent.json"), staged)
    digest = hashlib.sha256((old / "agent.json").read_bytes()).hexdigest()
    agent._atomic_json(str(revives / "pending-old.json"), {
        "schema": "agentctl-revive/v1", "name": "pending",
        "old_token": "pending-old", "new_token": "pending-new",
        "phase": "launching", "started_at": 0.0,
        "old_directory_device": old.stat().st_dev,
        "old_directory_inode": old.stat().st_ino,
        "new_directory_device": candidate.stat().st_dev,
        "new_directory_inode": candidate.stat().st_ino,
        "old_record_sha256": digest, "stopped_record_sha256": digest,
        "ready_record_sha256": None,
        "proof": {"kind": "missing", "pane_id": document["pane_id"],
                  "tab_id": document["tab_id"], "workspace_id": document["workspace_id"],
                  "cwd": document["cwd"], "terminal_id": None, "reported_agent": None,
                  "reported_session_agent": None, "reported_session_value": None,
                  "shell": None, "shell_executable": None}})
    return digest


def test_pending_old_generation_is_report_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import shutil

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    old = _clone_archive(path.parent, "pending", "pending-old", {})
    shutil.rmtree(path.parent)
    document = json.loads((old / "agent.json").read_text())
    revives = _private_directory(manager.registry / ".revives")
    candidate = _private_directory(_private_directory(revives / "pending-old") / "new")
    staged = dict(document, token="pending-new", lifecycle="running",
                  session_agent="codex", session_value=_X,
                  native_session={"schema": "agentctl-native-session/v1", "agent": "codex",
                                  "value": _X, "source": "observed"})
    staged["launch_spec"] = dict(staged["launch_spec"], native_session={
        "agent": "codex", "value": _X, "source": "observed"})
    agent._atomic_json(str(candidate / "agent.json"), staged)
    digest = hashlib.sha256((old / "agent.json").read_bytes()).hexdigest()
    agent._atomic_json(str(revives / "pending-old.json"), {
        "schema": "agentctl-revive/v1", "name": "pending",
        "old_token": "pending-old", "new_token": "pending-new",
        "phase": "launching", "started_at": 0.0,
        "old_directory_device": old.stat().st_dev,
        "old_directory_inode": old.stat().st_ino,
        "new_directory_device": candidate.stat().st_dev,
        "new_directory_inode": candidate.stat().st_ino,
        "old_record_sha256": digest, "stopped_record_sha256": digest,
        "ready_record_sha256": None,
        "proof": {"kind": "missing", "pane_id": document["pane_id"],
                  "tab_id": document["tab_id"], "workspace_id": document["workspace_id"],
                  "cwd": document["cwd"], "terminal_id": None, "reported_agent": None,
                  "reported_session_agent": None, "reported_session_value": None,
                  "shell": None, "shell_executable": None}})
    home = tmp_path / "codex-home"
    _codex_rollout(home, _X, tmp_path)
    _codex_rollout(home, _Y, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(home))
    report = manager.archived_native_session_backfill(apply=True)
    row = _row(report, "pending")
    assert row["status"] == "exactly-one" and row["appliable"] is False
    assert row["not_appliable_reason"] == "pending-revive"
    assert report["applied"] == 0
    assert hashlib.sha256((old / "agent.json").read_bytes()).hexdigest() == digest
    assert manager.archived_native_session_backfill()["applied"] == 0


@pytest.mark.parametrize("nested", [False, True])
def test_pending_tmux_revive_scans_but_python_revive_refuses(
    nested: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import shutil

    from agentctl.errors import AgentDeliveryError

    from .test_herdr_subagents import _nested_v2_record

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    document = dict(json.loads(path.read_text()), name="pending", token="pending-old",
                    adapter="tmux", backend="tmux")
    old = _private_directory(path.parent.parent / "pending-pending-old")
    agent._atomic_json(
        str(old / "agent.json"), _nested_v2_record(document) if nested else document)
    shutil.rmtree(path.parent)
    staged = dict(document, token="pending-new", lifecycle="running",
                  session_agent="codex", session_value=_X,
                  native_session={"schema": "agentctl-native-session/v1", "agent": "codex",
                                  "value": _X, "source": "observed"})
    staged["launch_spec"] = dict(staged["launch_spec"], native_session={
        "agent": "codex", "value": _X, "source": "observed"})
    digest = _write_pending_revive(manager, old, document, staged)
    home = tmp_path / "codex-home"
    _codex_rollout(home, _X, tmp_path)
    _codex_rollout(home, _Y, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(home))
    report = manager.archived_native_session_backfill(apply=True)
    row = _row(report, "pending")
    assert row["status"] == "exactly-one" and row["appliable"] is False
    assert row["not_appliable_reason"] == "pending-revive"
    assert report["applied"] == 0
    assert hashlib.sha256((old / "agent.json").read_bytes()).hexdigest() == digest
    owner = manager._live_identity_owner("codex", _X)
    assert owner is not None and owner.name == "pending"
    assert any(name == "pending" for name, _pane, _terminal in manager._peer_claims("other")())
    # Revive itself stays on the ordinary loader: Herdr only here.
    with pytest.raises(AgentDeliveryError, match="unsupported|invalid nested"):
        manager.revive("pending")


def test_apply_reads_claims_after_the_store_scan_and_stop_holds_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import subprocess
    import sys

    from agentctl import subagents

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    manager.start("second", cwd=str(tmp_path))
    live = _null_recorded_session(manager, "second")
    home = tmp_path / "codex-home"
    _codex_rollout(home, _X, tmp_path)
    monkeypatch.setenv("CODEX_HOME", str(home))
    original = subagents._ArchivedStoreScan

    class ClaimingScan(original):  # type: ignore[valid-type,misc]
        def __init__(self, records: object) -> None:
            super().__init__(records)
            # A stop claims the session while the store was scanned.
            document = json.loads(live.read_text())
            document["native_session"] = {
                "schema": "agentctl-native-session/v1", "agent": "codex",
                "value": _X, "source": "observed"}
            document["session_agent"], document["session_value"] = "codex", _X
            live.write_text(json.dumps(document))

    monkeypatch.setattr(subagents, "_ArchivedStoreScan", ClaimingScan)
    report = manager.archived_native_session_backfill(apply=True)
    assert report["applied"] == 0 and _row(report, "worker")["status"] == "none"
    assert json.loads(path.read_text())["native_session"] is None
    monkeypatch.setattr(subagents, "_ArchivedStoreScan", original)

    # A sessionless ordinary stop runs its runtime under the identity lock.
    _null_recorded_session(manager, "second")
    held: list[int] = []

    def runtime(*_args: object, **_kwargs: object) -> dict[str, object]:
        lock = manager.registry / ".identity.lock"
        held.append(subprocess.run(
            [sys.executable, "-c",
             "import fcntl,sys; f=open(sys.argv[1]); fcntl.flock(f, fcntl.LOCK_EX|fcntl.LOCK_NB)",
             str(lock)], check=False).returncode)
        return {"name": "second"}

    monkeypatch.setattr(manager, "_stop_runtime", runtime)
    manager.stop("second")
    assert held and held[0] != 0


def test_nested_resume_persists_and_duplicate_migrates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl.subagents import AgentRecord

    from .test_herdr_subagents import _nested_v2_record

    manager, _fake = setup(tmp_path, monkeypatch)
    path = _archived_sessionless(manager, tmp_path)
    template = json.loads(path.read_text())

    def nested_resume(name: str, session: str) -> dict[str, object]:
        nested = _nested_v2_record(template)
        nested.update({"name": name, "token": f"{name}-token"})
        launch = nested["launch"]
        assert isinstance(launch, dict)
        launch.update({"resume": session,
                       "argv": ["codex", "resume", session, "--no-alt-screen"]})
        return nested

    v3 = nested_resume("v3", _X)
    v3["schema"] = "agentctl-session/v3"
    v3.pop("session_agent")
    v3.pop("session_value")
    v3["native_session"] = None
    v3["goal"] = {"schema": "agentctl-goal/v1", "objective": v3.pop("goal"),
                  "message_id": v3.pop("goal_message_id"),
                  "native_command": v3.pop("goal_command")}
    for key in ("goal_delivery", "goal_session_id", "goal_messages"):
        v3.pop(key)
    directory = _private_directory(path.parent.parent / "v3-v3-token")
    agent._atomic_json(str(directory / "agent.json"), v3)
    report = manager.archived_native_session_backfill(apply=True)
    assert _row(report, "v3")["applied"] is True, report
    filled = json.loads((directory / "agent.json").read_text())
    assert filled["native_session"]["value"] == _X
    assert filled["native_session"]["source"] == "asserted"

    # Clearing a nested resume migrates to flat, never a broken row.
    duplicate = nested_resume("duplicate", _X)
    directory = _private_directory(path.parent.parent / "duplicate-duplicate-token")
    agent._atomic_json(str(directory / "agent.json"), duplicate)
    record = AgentRecord.load(directory / "agent.json", "duplicate")
    warning = manager._last_chance_native_session(record, None)
    assert warning is not None and "already bound" in warning
    document = record.to_document()
    assert document["schema"] == 1 and document["resume"] is None


def test_a_slotted_wrapper_record_refuses_before_any_slot_judgement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3328: the Rust wrapper records a slot in the same five flat fields
    # a pane lane uses, so this edition already refuses the record class
    # at load. That refusal is the whole safety story here — stop can't
    # archive the record or leave a slot judgement half-made, and the
    # slot fields round-trip untouched for the edition that owns them.
    from agentctl.errors import AgentDeliveryError

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = _null_recorded_session(manager)
    document = json.loads(path.read_text())
    document.update({
        "adapter": "harness-wrapper", "mode": "headless", "backend": "none",
        "slot": "lane1", "slot_project": str(tmp_path),
        "slot_isolation": "cgroup",
        "slot_path": str(tmp_path / "worktrees" / "slots" / "lane1"),
        "slot_checkout_alias": None,
        "headless": {"schema": "agentctl-headless/v1", "harness": "claude",
                     "session": _X},
    })
    path.write_text(json.dumps(document))
    before = path.read_bytes()
    with pytest.raises(AgentDeliveryError, match="unsupported runtime adapter"):
        manager.status("worker")
    with pytest.raises(AgentDeliveryError, match="unsupported runtime adapter"):
        manager.stop("worker")
    with pytest.raises(AgentDeliveryError, match="unsupported runtime adapter"):
        manager.revive("worker")
    assert path.read_bytes() == before


def test_a_codex_wrapper_lane_is_scanned_but_never_run_here(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1233 headless-codex: both editions answer to --mode headless
    # --harness codex, so the boundary has to hold in the refusals. The
    # census still sees the Rust lane's thread, while a command naming
    # it refuses at load and a turn-runner start that wanted the
    # wrapper's effort says which mechanism answered it.
    from agentctl.errors import AgentDeliveryError
    from agentctl.sessions import Sessions
    from agentctl.subagents import AgentRecord, _recorded_session_selectors

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = _null_recorded_session(manager)
    document = json.loads(path.read_text())
    document.update({
        "adapter": "harness-wrapper", "mode": "headless", "backend": "none",
        "harness": "codex",
        "headless": {"schema": "agentctl-headless/v1", "harness": "codex",
                     "session": _X},
    })
    path.write_text(json.dumps(document))
    before = path.read_bytes()

    scanned = AgentRecord._load_for_scan(path, "worker")
    assert _recorded_session_selectors(scanned) == [("headless.session", _X)]
    with pytest.raises(AgentDeliveryError, match="unsupported runtime adapter"):
        manager.status("worker")

    sessions = Sessions(manager.client, manager.registry)
    with pytest.raises(AgentDeliveryError) as repair:
        sessions.runtime_operation("worker", "repair")
    assert "harness-wrapper record" in str(repair.value)
    assert "adapter=turn-runner" in str(repair.value)
    assert "session census still read them" in str(repair.value)
    with pytest.raises(AgentDeliveryError) as start:
        sessions.start_session(
            "other", cwd=str(tmp_path), mode="headless", harness="codex",
            reasoning_effort="high")
    assert "does not support reasoning_effort" in str(start.value)
    assert "not the Rust harness-wrapper" in str(start.value)
    assert path.read_bytes() == before


def test_a_pending_codex_placeholder_counts_for_nothing_here(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1233 review: Codex hasn't named its thread yet, so the spec's
    # session is a placeholder. The census doesn't bind it, the
    # native-session mirror doesn't persist it, and doctor names the
    # lane pending rather than printing an id no rollout answers to.
    from agentctl.profiles import permission_bypass_flag
    from agentctl.subagents import (
        AgentRecord,
        _headless_session,
        _recorded_session_selectors,
        _session_bindings,
    )

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = _null_recorded_session(manager)
    document = json.loads(path.read_text())
    document.update({
        "adapter": "harness-wrapper", "mode": "headless", "backend": "none",
        "harness": "codex",
        "headless": {"schema": "agentctl-headless/v1", "harness": "codex",
                     "session": _X, "session_pending": True},
    })
    path.write_text(json.dumps(document))

    scanned = AgentRecord._load_for_scan(path, "worker")
    assert _headless_session(scanned) is None
    assert _recorded_session_selectors(scanned) == []
    assert _session_bindings(scanned) == []
    assert _mirror_headless_native_session(scanned) is False
    assert scanned.native_session is None
    findings, detail = manager._headless_doctor_findings(scanned, None)
    assert detail["session"] is None
    assert detail["session_pending"] is True
    assert "headless-session-missing" not in findings

    # The bypass is judged on the rendered exec in both editions: a
    # flag another option consumes as its value isn't one.
    assert permission_bypass_flag("codex", ["--yolo"]) is None
    assert permission_bypass_flag("codex", ["-mmodel-a", "--yolo"]) is None
    for missing in (["--color", "--yolo"], ["--model", "--yolo"],
                    ["--", "--yolo"], ["--yolo=false"]):
        assert permission_bypass_flag("codex", missing) is not None, missing
