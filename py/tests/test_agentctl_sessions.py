"""Unified registry and adapter boundaries, independent of terminal-server availability."""
from __future__ import annotations

import fcntl
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path
from subprocess import CompletedProcess
from typing import NamedTuple, cast

import pytest

from agentctl import cli, launch_spec, legacy_cli, mcp
from agentctl.client import CustomProcessIdentity, HerdrClient, Pane
from agentctl.errors import (
    AgentCtlError, AgentDeliveryError, AgentPending, AgentPossiblySubmitted, HerdrUnavailable,
)
from agentctl.profiles import (
    LaunchProfile,
    blocking_question_warning,
    check_required_env,
    configuration_root,
    effective_environment,
    hooks_trust_policy,
    load_configuration, load_profiles, permission_bypass_flag, probe_muse_model,
    reasoning_arguments,
    require_permission_bypass, required_env_for_launch,
    validate_muse_headless_arguments,
    validate_raw_harness_arguments, validate_structured_harness_argument_conflicts,
    workspace_for_registry,
)
from agentctl.sessions import Sessions
from agentctl.subagents import AgentRecord
from .test_herdr_subagents import FakeManagedClient


def setup(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Sessions, FakeManagedClient, list[str]]:
    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    fake = FakeManagedClient()
    sessions = Sessions(cast(HerdrClient, fake), tmp_path / "registry")
    calls: list[str] = []

    def worker(record: AgentRecord, action: str, **options: object) -> dict[str, object]:
        calls.append(action)
        return {"record": {"mode": "headless", "backend": record.backend,
                "session_id": "native-thread", "tmux_target": "workers:worker",
                "presentation_pane": "w1:headless"},
            "result": {"agents": [{"name": record.name, "status": "idle", "pending": 0, "runner_alive": True}]}}

    monkeypatch.setattr(sessions, "_worker", worker)
    return sessions, fake, calls


def test_claude_conversation_is_saved_before_launch_without_a_herdr_report(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import uuid
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    original_start = fake.start_agent
    selected: list[str] = []

    def start(name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float) -> None:
        saved = sessions.get(name)
        assert saved.native_session is not None
        conversation = saved.native_session["value"]
        assert str(uuid.UUID(conversation)) == conversation
        assert arguments[:2] == ("--session-id", conversation)
        assert arguments.count("--session-id") == 1 and "--resume" not in arguments
        selected.append(conversation)
        original_start(name, kind, pane_id, arguments, timeout=timeout)
        fake.infos[pane_id] = replace(fake.infos[pane_id], session_agent=None, session_value=None)

    monkeypatch.setattr(fake, "start_agent", start)
    result = sessions.start_session("worker", cwd=str(tmp_path), harness="claude", model="chosen", profile="owner-policy")
    native = {"schema": "agentctl-native-session/v1", "agent": "claude", "value": selected[0], "source": "asserted"}
    assert result["native_session"] == native
    assert result["session_value"] is None
    assert result["profile"] == "owner-policy" and result["model"] == "chosen"
    fake.offline = True
    assert sessions.status("worker")["native_session"] == native
    assert sessions.list()[0]["native_session"] == native


@pytest.mark.parametrize("harness", ["codex", "claude"])
def test_resume_keeps_the_selected_conversation_and_rejects_a_conflicting_report(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    original_start = fake.start_agent

    def start(name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float) -> None:
        original_start(name, kind, pane_id, arguments, timeout=timeout)
        fake.infos[pane_id] = replace(fake.infos[pane_id], session_value="wrong-conversation")

    monkeypatch.setattr(fake, "start_agent", start)
    with pytest.raises(AgentDeliveryError, match="different native conversation"):
        sessions.start_session("worker", cwd=str(tmp_path), harness=harness, resume="chosen-conversation", brief="must never arrive")
    record = sessions.get("worker")
    assert record.lifecycle == "launch_failed" and record.resume == "chosen-conversation"
    assert record.native_session is not None and record.native_session["value"] == "chosen-conversation"
    assert fake.submitted == [] and "--session-id" not in fake.launched[0][3]


@pytest.mark.parametrize("harness", ["codex", "muse"])
def test_native_conversation_is_captured_only_from_the_launched_harness(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    if harness == "muse":
        original_start = fake.start_pane_agent

        def start(name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
                  on_observed: Callable[[CustomProcessIdentity], None] | None = None,
                  hooks_trust: str | None = None,
                  on_hooks_trust: object = None,
                  on_hooks_trust_refused: object = None) -> CustomProcessIdentity:
            # The fake's custom launcher reports no conversation unless the test supplies one.
            identity = original_start(name, kind, pane_id, arguments, timeout=timeout, on_observed=on_observed, hooks_trust=hooks_trust,
                on_hooks_trust=on_hooks_trust, on_hooks_trust_refused=on_hooks_trust_refused)
            fake.infos[pane_id] = replace(fake.infos[pane_id], session_agent=kind, session_value="reported-conversation")
            return identity

        monkeypatch.setattr(fake, "start_pane_agent", start)
    result = sessions.start_session("worker", cwd=str(tmp_path), harness=harness)
    assert result["native_session"] == {
        "schema": "agentctl-native-session/v1", "agent": harness,
        "value": "reported-conversation" if harness == "muse" else "session-1", "source": "observed",
    }


@pytest.mark.parametrize("arguments", [("--session-id", "foreign"), ("--session-id=foreign",), ("--continue",), ("-rforeign",), ("-cforeign",), ("--fork-session",)])
@pytest.mark.parametrize("resume", [None, "chosen-conversation"])
def test_claude_raw_conversation_selectors_refuse_before_allocation(
    arguments: tuple[str, ...], resume: str | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="conversation selectors must use --resume"):
        sessions.start_session("worker", cwd=str(tmp_path), harness="claude", harness_args=arguments, resume=resume)
    assert fake.launched == [] and not (sessions.registry / "agents" / "worker").exists()


def test_flat_launch_metadata_validates_and_survives_rename_and_archival(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    result = sessions.start_session("worker", cwd=str(tmp_path), profile="local", model="chosen",
                                    reasoning_effort="high", environment=("SETTING=private-value",))
    assert result["environment_names"] == ["SETTING"] and "private-value" not in json.dumps(result)
    sessions.rename("worker", "reviewer")
    renamed = sessions.get("reviewer")
    assert renamed.native_session == result["native_session"] and renamed.profile == "local"
    stopped = sessions.stop("reviewer")
    archived = json.loads((Path(str(stopped["archive"])) / "agent.json").read_text())
    assert archived["native_session"] == result["native_session"]
    assert archived["profile"] == "local" and archived["reasoning_effort"] == "high"
    legacy = dict(archived)
    for key in ("native_session", "profile", "reasoning_effort", "slot", "slot_project", "slot_isolation", "environment_names"):
        legacy.pop(key)
    legacy["future_field"] = {"keep": True}
    restored = AgentRecord._from_value(legacy, tmp_path / "agent.json", "reviewer")
    assert restored.native_session is None and restored.to_document()["future_field"] == {"keep": True}
    conflicting = dict(archived)
    conflicting["native_session"] = {**cast(dict[str, str], archived["native_session"]), "value": "another-conversation"}
    with pytest.raises(AgentDeliveryError, match="conflicting native session"):
        AgentRecord._from_value(conflicting, tmp_path / "agent.json", "reviewer")


@pytest.mark.parametrize("resume", ["", "bad\0session"])
def test_invalid_resume_refuses_before_allocating_a_record(
    resume: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="native session id must be nonempty"):
        sessions.start_session("worker", cwd=str(tmp_path), resume=resume)
    assert fake.launched == [] and not (sessions.registry / "agents" / "worker").exists()


def test_legacy_resume_cannot_be_rebound_to_a_different_conversation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), resume="original-conversation")
    record = sessions.get("worker")
    record.native_session = None
    record.session_agent = record.session_value = None
    sessions._save(record)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], session_agent=None, session_value=None)
    path = sessions.registry / "agents/worker/agent.json"
    before = path.read_bytes()
    with pytest.raises(AgentDeliveryError, match="already bound"):
        sessions.bind_session("worker", "replacement-conversation")
    assert path.read_bytes() == before and sessions.get("worker").resume == "original-conversation"


@pytest.mark.parametrize("provider,value", [("codex", ""), ("codex", "bad\0id"), ("claude", None), (None, "incomplete")])
def test_malformed_native_reports_leave_a_loadable_failed_launch(
    provider: str | None, value: str | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    original_start = fake.start_agent

    def start(name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float) -> None:
        original_start(name, kind, pane_id, arguments, timeout=timeout)
        fake.infos[pane_id] = replace(fake.infos[pane_id], session_agent=provider, session_value=value)

    monkeypatch.setattr(fake, "start_agent", start)
    with pytest.raises(AgentDeliveryError, match="native session identity"):
        sessions.start_session("worker", cwd=str(tmp_path), resume="selected", brief="never send")
    record = sessions.get("worker")
    assert record.lifecycle == "launch_failed" and record.session_value is None
    assert record.native_session is not None and record.native_session["value"] == "selected"
    assert fake.submitted == []


def _turn_selectors(record: AgentRecord, session: str) -> None:
    """Name one conversation in every selector a turn record can carry."""
    record.session_agent, record.session_value = record.harness, session
    record.resume = record.goal_session_id = session
    record.set_launch_spec(launch_spec.build(
        source="anchor", captured_at=record.created_at, harness=record.harness,
        executable=None, argv=[], cwd=record.cwd,
        native_session=(session, "observed")))


def test_headless_reset_clears_the_recovery_conversation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless")
    started = sessions.get("worker")
    assert started.native_session is not None
    # #1603 agentctl-orphaned-harness: no copy of the reset
    # conversation survives in any selector to veto the next one.
    _turn_selectors(started, started.native_session["value"])
    sessions._save(started)

    def worker(record: AgentRecord, action: str, **options: object) -> dict[str, object]:
        assert action == "reset"
        return {"record": {"mode": "headless", "session_id": None}, "result": {"reset": True}}

    monkeypatch.setattr(sessions, "_worker", worker)
    sessions.runtime_operation("worker", "reset")
    record = sessions.get("worker")
    assert record.native_session is None and record.session_value is None
    assert record.session_agent is None
    assert record.resume is None and record.goal_session_id is None
    assert record.launch_spec is not None and record.launch_spec["native_session"] is None


@pytest.mark.parametrize("action", ["repair", "migrate"])
def test_headless_sync_aligns_every_selector_with_the_worker(
    action: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the worker is authoritative for
    # a turn conversation, so repair and migrate keep selectors that
    # name its session and clear copies of another one, never leaving
    # a disagreement behind.
    sessions, _fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless")
    started = sessions.get("worker")
    assert started.native_session is not None
    old = started.native_session["value"]
    _turn_selectors(started, old)
    sessions._save(started)
    reported = [old]

    def worker(record: AgentRecord, called: str, **options: object) -> dict[str, object]:
        assert called == action
        return {"record": {"mode": "headless", "session_id": reported[0]},
                "result": {action: True}}

    monkeypatch.setattr(sessions, "_worker", worker)
    sessions.runtime_operation("worker", action)
    record = sessions.get("worker")
    assert record.resume == record.goal_session_id == old
    assert record.launch_spec is not None
    assert cast(dict[str, str], record.launch_spec["native_session"])["value"] == old

    reported[0] = "sess-new"
    sessions.runtime_operation("worker", action)
    record = sessions.get("worker")
    assert record.session_agent == record.harness
    assert record.session_value == "sess-new"
    assert record.native_session is not None and record.native_session["value"] == "sess-new"
    assert record.resume is None and record.goal_session_id is None
    assert record.launch_spec is not None and record.launch_spec["native_session"] is None


def test_asserted_recovery_conversation_cannot_authorize_input_without_anchors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), harness="claude")
    record = sessions.get("worker")
    assert record.native_session is not None and record.native_session["source"] == "asserted"
    record.session_agent = record.session_value = None
    record.harness_identity = None
    record.anchor_rule = None
    sessions._save(record)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], session_agent=None, session_value=None)
    with pytest.raises(AgentDeliveryError, match="anchor|pinned"):
        sessions.send_session("worker", "must stay pending", ready_timeout=0)
    assert fake.submitted == []


def _write_project_configuration(tmp_path: Path, workspace: object) -> Path:
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    path = directory / "profiles.json"
    path.write_text(json.dumps({
        "schema": "agentctl-profiles/v1",
        "workspace": workspace,
        "profiles": {},
    }), encoding="utf-8")
    path.chmod(0o600)
    return path


def test_a_muse_profile_without_the_question_kill_flag_warns() -> None:
    # #1158, mirroring the Rust edition: only Muse is detectable from argv.
    bare = LaunchProfile(
        "coord", "muse", "interactive", None, None, ("--trust-workspace",), (),
    )
    warning = blocking_question_warning("muse", bare.argv)
    assert warning is not None and "--disable-request-user-input" in warning
    assert bare.public()["blocking_question_warning"] == warning
    guarded = LaunchProfile(
        "coord", "muse", "interactive", None, None,
        ("--trust-workspace", "--disable-request-user-input"), (),
    )
    assert blocking_question_warning("muse", guarded.argv) is None
    assert "blocking_question_warning" not in guarded.public()
    assert blocking_question_warning("claude", bare.argv) is None
    assert blocking_question_warning("codex", bare.argv) is None


def test_interactive_profiles_require_a_permission_bypass_flag(tmp_path: Path) -> None:
    # #1822: without the flag the profile refuses to load, naming the
    # profile, the harness, and the exact flag to add.
    for harness, flag in (
        ("claude", "--dangerously-skip-permissions"),
        ("codex", "--dangerously-bypass-approvals-and-sandbox"),
        ("muse", "--approval-mode never"),
    ):
        root = tmp_path / harness
        root.mkdir()
        _write_profiles(root, {"lane": {"harness": harness, "mode": "interactive"}})
        with pytest.raises(AgentDeliveryError) as refused:
            load_profiles(root)
        message = str(refused.value)
        assert "lane" in message and harness in message and flag in message
    # Either accepted spelling, split or =-joined, loads.
    for harness, argv in (
        ("claude", ["--dangerously-skip-permissions"]),
        ("claude", ["--permission-mode", "bypassPermissions"]),
        ("claude", ["--permission-mode=bypassPermissions"]),
        ("codex", ["--dangerously-bypass-approvals-and-sandbox"]),
        ("codex", ["--yolo"]),
        ("muse", ["--approval-mode", "never"]),
        ("muse", ["--approval-mode=never"]),
        ("muse", ["--yolo"]),
        ("muse", ["--approval-mode=never", "--yolo"]),
    ):
        assert permission_bypass_flag(harness, argv) is None
        require_permission_bypass("agent 'lane' launch", harness, argv)
    with pytest.raises(AgentDeliveryError):
        require_permission_bypass("agent 'lane' launch", "codex", ["--model", "m"])
    # Headless profiles carry no raw argv for codex and stay loadable.
    headless = tmp_path / "headless"
    headless.mkdir()
    _write_profiles(headless, {"lane": {"harness": "codex", "mode": "headless"}})
    load_profiles(headless)
    # agentcloud loads and only warns: no bypass flag is known for it.
    cloudy = tmp_path / "cloudy"
    cloudy.mkdir()
    _write_profiles(cloudy, {"cloud": {"harness": "agentcloud", "mode": "interactive"}})
    _path, profiles = load_profiles(cloudy)
    warning = profiles["cloud"].public()["permission_bypass_warning"]
    assert isinstance(warning, str) and "no bypass flag known" in warning


def test_project_configuration_exposes_a_bounded_workspace_policy(tmp_path: Path) -> None:
    _write_project_configuration(tmp_path, "project-agents")
    path, profiles, workspace = load_configuration(tmp_path)
    assert path == tmp_path / ".agentctl/profiles.json"
    assert profiles == {}
    assert workspace == "project-agents"
    assert workspace_for_registry(tmp_path / ".agentctl") == "project-agents"
    assert workspace_for_registry(tmp_path / "unrelated-registry") is None


def test_project_configuration_accepts_the_shared_term_backend_key(tmp_path: Path) -> None:
    # The Rust edition selects its terminal backend from this key in the
    # shared profiles file; this edition validates and ignores it.
    _write_project_configuration(tmp_path, "project-agents")
    path = tmp_path / ".agentctl/profiles.json"
    document = json.loads(path.read_text(encoding="utf-8"))
    document["term_backend"] = "tmux"
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    load_configuration(tmp_path)
    document["term_backend"] = "screen"
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    with pytest.raises(AgentDeliveryError, match="term_backend must be"):
        load_configuration(tmp_path)


def test_hooks_trust_policy_precedence_and_fail_closed(tmp_path: Path) -> None:
    # Built-in default: decline, with no config at all (#1932).
    assert hooks_trust_policy(tmp_path, tmp_path / "registry") == ("decline", "built-in default")
    # Registry default (top level) beats the built-in; a profile beats both.
    _write_profiles(tmp_path, {
        "plain": {"harness": "muse", "mode": "interactive", "argv": ["--approval-mode=never"]},
        "own": {"harness": "muse", "mode": "interactive", "argv": ["--approval-mode=never"],
                "muse_hooks_trust": "decline"},
    })
    path = tmp_path / ".agentctl/profiles.json"
    document = json.loads(path.read_text(encoding="utf-8"))
    document["muse_hooks_trust"] = "trust"
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    registry = tmp_path / "registry"
    assert hooks_trust_policy(tmp_path, registry, "plain") == ("trust", "registry default in profiles.json")
    assert hooks_trust_policy(tmp_path, registry, "own") == ("decline", "profile 'own' in profiles.json")
    assert hooks_trust_policy(tmp_path, registry) == ("trust", "registry default in profiles.json")
    # The parsed profile carries the setting too.
    assert load_profiles(tmp_path)[1]["own"].muse_hooks_trust == "decline"
    # An invalid value refuses at load, at either level (fail closed).
    document["muse_hooks_trust"] = "sometimes"
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    with pytest.raises(AgentDeliveryError, match="muse_hooks_trust must be"):
        hooks_trust_policy(tmp_path, registry)
    with pytest.raises(AgentDeliveryError, match="muse_hooks_trust must be"):
        load_configuration(tmp_path)
    document["muse_hooks_trust"] = "trust"
    document["profiles"]["own"]["muse_hooks_trust"] = "maybe"
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    with pytest.raises(AgentDeliveryError, match="muse_hooks_trust must be"):
        hooks_trust_policy(tmp_path, registry, "own")
    # A non-string value refuses too, never coercing.
    document["profiles"]["own"]["muse_hooks_trust"] = True
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    with pytest.raises(AgentDeliveryError, match="muse_hooks_trust must be"):
        hooks_trust_policy(tmp_path, registry, "own")


def test_permission_policy_keys_are_known_and_fail_closed(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    # #2421: both editions know the keys (no unknown-key warning) and refuse
    # a bad value at either level; only the Rust edition acts on them.
    _write_profiles(tmp_path, {
        "own": {"harness": "claude", "mode": "interactive", "argv": ["--dangerously-skip-permissions"],
                "permission_prompts": "report", "permission_deny_after_s": 120, "approval_timeout_s": 0},
    })
    path = tmp_path / ".agentctl/profiles.json"
    document = json.loads(path.read_text(encoding="utf-8"))
    document["approval_timeout_s"] = 600
    document["permission_prompts"] = "deny"
    document["permission_deny_after_s"] = 60
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    assert "own" in load_profiles(tmp_path)[1]
    assert "does not know" not in capsys.readouterr().err
    for level, key, value, needle in [
        ("top", "approval_timeout_s", 5, "approval_timeout_s must be 0"),
        ("top", "permission_deny_after_s", 7200, "permission_deny_after_s must be"),
        ("profile", "permission_prompts", "approve", "permission_prompts must be"),
        ("profile", "approval_timeout_s", True, "approval_timeout_s must be 0"),
    ]:
        broken = json.loads(json.dumps(document))
        (broken if level == "top" else broken["profiles"]["own"])[key] = value
        path.write_text(json.dumps(broken), encoding="utf-8")
        path.chmod(0o600)
        with pytest.raises(AgentDeliveryError, match=needle):
            load_configuration(tmp_path)


def test_project_configuration_ignores_unknown_top_level_keys_with_one_warning(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # A key a newer agentctl adds must not break this one, at the top or inside a profile (#809
    # chat-bridge-json-forward-compat); each is named, by its path, in one warning.
    import agentctl.profiles as profiles_module
    monkeypatch.setattr(profiles_module, "_warned_unknown_keys", False)
    _write_project_configuration(tmp_path, "project-agents")
    path = tmp_path / ".agentctl/profiles.json"
    document = json.loads(path.read_text(encoding="utf-8"))
    document["zz_future"] = {"on": True}
    document["a_future"] = 1
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    assert load_configuration(tmp_path)[2] == "project-agents"
    load_configuration(tmp_path)
    assert capsys.readouterr().err == (
        f"agentctl: warning: profile config {path} has key(s) this agentctl does not "
        "know: a_future, zz_future; ignoring them (a newer agentctl may use them)\n"
    )
    monkeypatch.setattr(profiles_module, "_warned_unknown_keys", False)
    document["profiles"] = {"worker": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "surprise": 1}}
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    assert "worker" in load_configuration(tmp_path)[1]
    assert capsys.readouterr().err == (
        f"agentctl: warning: profile config {path} has key(s) this agentctl does not "
        "know: a_future, profiles.worker.surprise, zz_future; ignoring them (a newer agentctl may "
        "use them)\n"
    )


@pytest.mark.parametrize(
    "workspace", ["", " leading", "trailing ", "line\nfeed", "tab\tlabel", "x" * 129],
)
def test_project_configuration_rejects_ambiguous_workspace_labels(
    tmp_path: Path, workspace: str,
) -> None:
    _write_project_configuration(tmp_path, workspace)
    with pytest.raises(AgentDeliveryError, match="workspace must be"):
        load_configuration(tmp_path)


def test_cli_list_reports_every_row_and_exits_nonzero_for_malformed_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path))
    invalid = sessions.registry / "agents" / "broken"
    invalid.mkdir(mode=0o700)
    (invalid / "agent.json").write_text("{}", encoding="utf-8")
    (invalid / "agent.json").chmod(0o600)
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))

    assert cli.main(["--registry", str(sessions.registry), "list"]) == 1
    rows = json.loads(capsys.readouterr().out)
    assert [row["name"] for row in rows] == ["broken", "worker"]
    assert rows[0]["record_error"] is True
    assert rows[1]["agent_status"] == "idle"


def test_cli_list_skips_a_recordless_directory_under_agents(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # #1359 restore-report-under-agents: agents/restore-reports/ holds
    # report files, not an agent; listing skips it and exits 0.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path))
    reports = sessions.registry / "agents" / "restore-reports"
    reports.mkdir(mode=0o700)
    (reports / "11111111-2222-3333-4444-555555555555.json").write_text(
        '{"complete": true}', encoding="utf-8",
    )
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))

    assert cli.main(["--registry", str(sessions.registry), "list"]) == 0
    rows = json.loads(capsys.readouterr().out)
    assert [row["name"] for row in rows] == ["worker"]


@pytest.mark.parametrize("first,second", [("interactive", "headless"), ("headless", "interactive"), ("headless", "headless")])
def test_modes_share_names_and_preserve_the_original_generation(first: str, second: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    first_record = sessions.start_session("worker", cwd=str(tmp_path), mode=first)
    launches = len(fake.launched) + calls.count("start")
    with pytest.raises(AgentDeliveryError, match="already registered"):
        sessions.start_session("worker", cwd=str(tmp_path), mode=second)
    assert sessions.get("worker").token == first_record["token"]
    assert len(fake.launched) + calls.count("start") == launches
    assert len(sessions.list()) == 1


@pytest.mark.parametrize("mode", ["interactive", "headless"])
def test_retirement_reuses_a_name_only_with_a_new_generation_and_stable_lock(mode: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, _ = setup(tmp_path, monkeypatch)
    original = sessions.start_session("worker", cwd=str(tmp_path), mode=mode)
    lock = tmp_path / "registry/locks/worker.lock"
    inode = lock.stat().st_ino
    stopped = sessions.stop("worker")
    archive = Path(str(stopped["archive"]))
    assert json.loads((archive / "agent.json").read_text())["token"] == original["token"]
    replacement = sessions.start_session("worker", cwd=str(tmp_path), mode=mode)
    assert replacement["token"] != original["token"]
    assert lock.stat().st_ino == inode


@pytest.mark.parametrize("mode", ["interactive", "headless"])
@pytest.mark.parametrize("operation", ["send", "stop", "attach", "wait"])
def test_dispatch_never_follows_a_name_into_a_replacement_generation(mode: str, operation: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode=mode)
    original_load = sessions._load
    replaced = False

    def load(name: str) -> AgentRecord:
        nonlocal replaced
        record = original_load(name)
        if not replaced:
            replaced = True
            # Model a retirement/relaunch after routing inspected the old record,
            # before it acquired this name's lifecycle lock.
            sessions._save(replace(record, token="replacement-generation"))
        return record

    monkeypatch.setattr(sessions, "_load", load)
    calls.clear()
    with pytest.raises(AgentDeliveryError, match="replaced"):
        if operation == "send":
            sessions.send_session("worker", "old generation task")
        elif operation == "stop":
            sessions.stop("worker")
        elif operation == "attach":
            sessions.attach("worker")
        else:
            sessions.wait("worker", timeout=0)
    assert not fake.submitted and not fake.closed
    assert not calls
    assert original_load("worker").token == "replacement-generation"


@pytest.mark.parametrize("mode", ["interactive", "headless"])
def test_pausing_blocks_input_but_preserves_readiness_and_the_running_session(mode: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    record = sessions.start_session("worker", cwd=str(tmp_path), mode=mode)
    sessions.pause("worker")
    calls.clear()
    with pytest.raises(AgentDeliveryError, match="paused"):
        sessions.send_session("worker", "should wait")
    if mode == "interactive":
        with pytest.raises(AgentDeliveryError, match="paused"):
            sessions.drain("worker")
        with pytest.raises(AgentDeliveryError, match="paused"):
            sessions.goal("worker", "do work")
    else:
        with pytest.raises(AgentDeliveryError, match="paused"):
            sessions.runtime_operation("worker", "reset")
    assert not fake.submitted and not calls
    assert sessions.wait("worker", timeout=0)["token"] == record["token"]
    assert sessions.get("worker").paused
    sessions.pause("worker", paused=False)
    sessions.send_session("worker", "continue")
    assert fake.submitted == ["continue"] if mode == "interactive" else "send" in calls


def test_native_goal_and_transcript_boundaries_are_honest(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, _ = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path))
    capabilities = cast(list[str], sessions.status("worker")["capabilities"])
    assert "terminal-snapshot" in capabilities
    assert "final-answer" not in capabilities
    with pytest.raises(AgentDeliveryError, match="snapshots"):
        sessions.read_session("worker", output="last")


def test_headless_start_rejects_interactive_tab_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="headless start does not accept.*environment"):
        sessions.start_session(
            "worker",
            cwd=str(tmp_path),
            mode="headless",
            environment=("META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",),
        )
    assert fake.environments == []
    assert calls == []
    assert not (tmp_path / "registry").exists()


@pytest.mark.parametrize(
    "arguments",
    [
        ("--session-id=foreign",),
        ("--json",),
        ("--prompt-file=/tmp/prompt",),
        ("resume",),
        ("--",),
        ("--api-key-stdin",),
        ("--provider", "meta"),
    ],
)
def test_headless_muse_reserves_session_prompt_and_precedence_options(
    arguments: tuple[str, ...], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError):
        sessions.start_session(
            "worker", cwd=str(tmp_path), mode="headless", harness="muse",
            harness_args=arguments,
        )
    assert fake.environments == []
    assert calls == []
    assert not (tmp_path / "registry").exists()


def test_reasoning_arguments_match_the_rust_effort_levels() -> None:
    for level in ("max", "ultra"):
        assert reasoning_arguments("codex", level) == (
            "--config", f"model_reasoning_effort={level}",
        )
    assert reasoning_arguments("claude", "max") == ("--effort", "max")
    assert reasoning_arguments("muse", "ultra") == ("--reasoning-effort", "ultra")
    with pytest.raises(AgentDeliveryError, match="accepted levels"):
        reasoning_arguments("claude", "ultra")
    with pytest.raises(AgentDeliveryError, match="accepted levels"):
        reasoning_arguments("codex", "none")
    with pytest.raises(AgentDeliveryError, match="unsupported reasoning effort"):
        reasoning_arguments("codex", "bogus")


def test_headless_muse_accepts_compiled_effort_and_repeatable_literal_options() -> None:
    validate_muse_headless_arguments([
        "--reasoning-effort", "ultra", "--image=first.png", "--image=second.png",
    ])


def test_headless_muse_refuses_raw_duplicate_structured_options_before_allocation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="model field"):
        sessions.start_session(
            "worker", cwd=str(tmp_path), mode="headless", harness="muse",
            model="structured", harness_args=("--model=raw",),
        )
    with pytest.raises(AgentDeliveryError, match="reasoning effort"):
        sessions.start_session(
            "worker", cwd=str(tmp_path), mode="headless", harness="muse",
            reasoning_effort="ultra", harness_args=("--effort", "low"),
        )
    assert not (tmp_path / "registry").exists()
    assert fake.environments == []
    assert calls == []


def test_headless_muse_rejects_string_harness_arguments_before_allocation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, calls = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="headless harness arguments"):
        sessions.start_session(
            "worker", cwd=str(tmp_path), mode="headless", harness="muse",
            harness_args="--image=not-a-sequence-of-arguments",
        )
    assert not (tmp_path / "registry").exists()
    assert fake.environments == []
    assert calls == []


def test_cli_headless_muse_profile_reaches_worker_with_exact_structured_arguments(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    config = directory / "profiles.json"
    config.write_text(json.dumps({
        "schema": "agentctl-profiles/v1",
        "profiles": {
            "watermelon-exec": {
                "harness": "muse",
                "mode": "headless",
                "model": "kiki_gb300_mxfp8_6p2_840_nwr",
                "reasoning_effort": "ultra",
                "argv": ["--image=first.png", "--image=second.png"],
                "env": {},
            },
        },
    }), encoding="utf-8")
    config.chmod(0o600)
    fake = FakeManagedClient()
    captured: list[dict[str, object]] = []

    def worker(
        _sessions: Sessions, record: AgentRecord, action: str, **options: object,
    ) -> dict[str, object]:
        if action == "start":
            captured.append(dict(options))
        return {
            "record": {
                "mode": "headless", "backend": record.backend,
                "session_id": "native-thread", "tmux_target": "workers:worker",
                "presentation_pane": "w1:headless",
            },
            "result": {
                "agents": [{
                    "name": record.name, "status": "idle", "pending": 0,
                    "runner_alive": True,
                }],
            },
        }

    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    monkeypatch.setattr(Sessions, "_worker", worker)
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path),
        "--registry", str(tmp_path / "registry"),
        "--profile", "watermelon-exec", "--brief", "return PROFILE_OK",
    ]) == 0
    status = json.loads(capsys.readouterr().out)
    assert status["name"] == "worker"
    assert status["adapter"] == "turn-runner"
    assert len(captured) == 1
    assert captured[0]["harness"] == "muse"
    assert captured[0]["model"] == "kiki_gb300_mxfp8_6p2_840_nwr"
    assert captured[0]["harness_args"] == [
        "--reasoning-effort", "ultra", "--image=first.png", "--image=second.png",
    ]
    assert captured[0]["brief"] == "return PROFILE_OK"
    assert fake.launched == []


def _write_profiles(root: Path, profiles: dict[str, object]) -> None:
    subprocess.run(["/usr/bin/git", "init", "-q", str(root)], check=True)
    (root / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = root / ".agentctl"
    directory.mkdir(mode=0o700)
    config = directory / "profiles.json"
    config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": profiles}),
                      encoding="utf-8")
    config.chmod(0o600)


_CLOUD_PROFILE: dict[str, object] = {
    "harness": "agentcloud", "mode": "interactive", "model": "provider-model",
    "reasoning_effort": "high", "argv": ["--skill=builder", "--narration"],
    "env": {"TAB_SETTING": "1"},
    "agentcloud": {"harness": "claude-code", "provision": True,
                   "envspec": "<envspec>", "purpose": "<purpose>"},
}


def test_agentcloud_profile_is_listed_as_rust_only_without_breaking_other_profiles(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    _write_profiles(tmp_path, {
        "cloud": _CLOUD_PROFILE,
        "local": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "env": {}},
    })
    _path, profiles = load_profiles(tmp_path)
    assert profiles["local"].harness == "codex"
    assert profiles["local"].agentcloud is None
    assert cli.main(["profiles", "--cwd", str(tmp_path)]) == 0
    listed = {item["name"]: item for item in json.loads(capsys.readouterr().out)["profiles"]}
    assert listed["cloud"]["requires_edition"] == "rust"
    assert listed["cloud"]["agentcloud"] == {
        "harness": "claude-code", "provision": True, "envspec": "<envspec>",
        "purpose": "<purpose>", "workspace": None, "node_id": None,
    }
    assert listed["cloud"]["argv_count"] == 2
    assert listed["cloud"]["environment"] == ["TAB_SETTING"]
    assert "requires_edition" not in listed["local"]
    assert "agentcloud" not in listed["local"]


def test_agentcloud_title_and_placeholders_are_listed_as_written(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    _write_profiles(tmp_path, {"cloud": {
        **_CLOUD_PROFILE,
        "agentcloud": {"harness": "claude-code", "node_id": "{fqdn}", "workspace": "{cwd}",
                       "title": "{name}-{host}"},
    }})
    assert cli.main(["profiles", "--cwd", str(tmp_path)]) == 0
    listed = json.loads(capsys.readouterr().out)["profiles"][0]
    assert listed["agentcloud"] == {
        "harness": "claude-code", "provision": False, "envspec": None, "purpose": None,
        "workspace": "{cwd}", "node_id": "{fqdn}", "title": "{name}-{host}",
    }


def test_explicit_null_agentcloud_on_a_local_profile_means_absent(tmp_path: Path) -> None:
    _write_profiles(tmp_path, {
        "local": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "agentcloud": None},
    })
    _path, profiles = load_profiles(tmp_path)
    assert profiles["local"].agentcloud is None
    assert "agentcloud" not in profiles["local"].public()


def test_a_profile_role_and_protocol_are_checked_like_the_rust_edition(tmp_path: Path) -> None:
    # The Rust chat bridge stamps requests with them; this edition only checks them.
    _write_profiles(tmp_path, {
        "lead": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "role": "liaison",
                 "protocol": "hands-delegating"},
    })
    _path, profiles = load_profiles(tmp_path)
    assert "role" not in profiles["lead"].public()
    for key, value in (("role", "boss"), ("protocol", "telepathy")):
        root = tmp_path / key
        root.mkdir()
        _write_profiles(root, {"lead": {"harness": "codex", "mode": "interactive", key: value}})
        with pytest.raises(AgentDeliveryError, match=f"{key} must be one of"):
            load_profiles(root)


@pytest.mark.parametrize("arguments", [
    ["--profile", "cloud"],
    ["--harness", "agentcloud"],
])
def test_python_refuses_to_start_agentcloud_and_names_the_rust_edition(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
    arguments: list[str],
) -> None:
    _write_profiles(tmp_path, {"cloud": _CLOUD_PROFILE})
    fake = FakeManagedClient()
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    registry = tmp_path / "registry"
    assert cli.main([
        "start", "sub-cloud", "--cwd", str(tmp_path), "--registry", str(registry),
        *arguments, "--brief", "task",
    ]) == 2
    error = capsys.readouterr().err
    assert "only the Rust edition of agentctl implements" in error
    assert "agentctl profiles --cwd" in error
    assert not registry.exists()
    assert fake.launched == []
    assert fake.environments == []


def test_python_refuses_attach_self_and_names_the_rust_edition(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    registry = tmp_path / "registry"
    assert cli.main([
        "attach-self", "coordinator", "--cwd", str(tmp_path), "--registry", str(registry),
    ]) == 2
    assert "only the Rust edition of agentctl implements" in capsys.readouterr().err
    assert not registry.exists()


@pytest.mark.parametrize(("change", "expected"), [
    ({"mode": "headless"}, "harness/mode combination"),
    ({"harness": "claude"}, "agentcloud block"),
    ({"agentcloud": {"envspec": "<envspec>"}}, "without provision"),
    ({"agentcloud": {"provision": True, "node_id": "node-a"}}, "choose one"),
    ({"agentcloud": {"workspace": "relative"}}, "absolute path"),
    ({"agentcloud": {"harness": "claude"}}, "claude-code"),
    ({"agentcloud": {"provision": "yes"}}, "true or false"),
    ({"agentcloud": {"title": "{nme}"}}, "unknown placeholder"),
    ({"agentcloud": {"title": "open {name"}}, "unknown placeholder"),
    ({"agentcloud": {"title": " "}}, "title must be a nonempty single-line string"),
    ({"agentcloud": {"workspace": "relative{cwd}"}}, "absolute path"),
    ({"argv": ["--title=other"]}, "--title"),
    ({"argv": ["--skill", "builder"]}, "--option=value"),
    ({"argv": ["--token=abc"]}, "secret"),
])
def test_agentcloud_profiles_refuse_the_same_shapes_as_the_rust_edition(
    tmp_path: Path, change: dict[str, object], expected: str,
) -> None:
    profile = {**_CLOUD_PROFILE, "agentcloud": {}, "argv": [], **change}
    if profile["mode"] == "headless":
        profile["env"] = {}
    _write_profiles(tmp_path, {"cloud": profile})
    with pytest.raises(AgentDeliveryError, match=expected):
        load_profiles(tmp_path)


def test_mcp_routes_into_the_cli_registry_and_honors_its_pause(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, fake, _ = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path))
    monkeypatch.setattr(cli, "HerdrClient", lambda **_: fake)
    monkeypatch.setenv("AGENTCTL_AGENT", "lead")
    registry = str(tmp_path / "registry")
    assert mcp.call_tool("agent_pause", {"name": "worker"}, registry, "unused")["isError"] is False
    assert sessions.get("worker").paused
    result = mcp.call_tool("agent_send", {"name": "worker", "text": "do not send"}, registry, "unused")
    assert result["isError"] is True
    assert not fake.submitted
    assert mcp.call_tool("agent_resume", {"name": "worker"}, registry, "unused")["isError"] is False
    assert mcp.call_tool("agent_send", {"name": "worker", "text": "--literal prompt"}, registry, "unused")["isError"] is False
    # The CLI opens every prompt with its sender header (#609 sender-header-mandatory).
    assert fake.submitted == ["[from lead via agentctl · reply: agentctl send lead]\n--literal prompt"]


def test_headless_herdr_attach_checks_pane_ownership_and_focuses_its_tab(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, fake, _ = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless")
    fake.presentations.append(Pane("w1:headless", "workers:worker", "w1"))
    focused: list[str] = []
    monkeypatch.setattr(fake, "focus_tab", focused.append, raising=False)
    assert sessions.attach("worker")["focused"] == "tab"
    assert focused == ["workers:worker"]
    fake.presentations[0] = Pane("w1:headless", "different-tab", "w1")
    with pytest.raises(AgentDeliveryError, match="no longer belongs"):
        sessions.attach("worker")
    assert focused == ["workers:worker"]


@pytest.mark.parametrize("inside", [True, False])
def test_tmux_attach_uses_exact_window_identity_and_releases_lifecycle_lock(inside: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    import agentctl.sessions as module
    sessions, _, _ = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless", backend="tmux")
    if inside:
        monkeypatch.setenv("TMUX", "/tmp/socket,123,0")
    else:
        monkeypatch.delenv("TMUX", raising=False)
    commands: list[list[str]] = []

    def control(command: list[str]) -> CompletedProcess[str]:
        commands.append(command)
        return CompletedProcess(command, 0, "@123\n", "")

    def attach(command: list[str], **_: object) -> CompletedProcess[str]:
        descriptor = os.open(tmp_path / "registry/locks/worker.lock", os.O_RDONLY)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(descriptor)
        commands.append(command)
        return CompletedProcess(command, 0, "", "")

    monkeypatch.setattr(module, "_bounded_control_command", control)
    monkeypatch.setattr(subprocess, "run", attach)
    monkeypatch.setattr(sys.stdin, "isatty", lambda: True)
    monkeypatch.setattr(sys.stdout, "isatty", lambda: True)
    result = sessions.attach("worker")
    assert result["focused"] == "window"
    assert commands[0] == ["tmux", "display-message", "-p", "-t", "=workers:=worker", "#{window_id}"]
    assert commands[1] == ["tmux", "select-window" if inside else "attach-session", "-t", "@123"]


def test_nested_stop_receipt_paths_follow_the_canonical_archive(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, _ = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless")

    def worker(record: AgentRecord, action: str, **_: object) -> dict[str, object]:
        assert action == "stop" and record.runtime_home
        archived = Path(record.runtime_home) / "state/_archive/worker"
        archived.mkdir(parents=True)
        (archived / "turn.log").write_text("completed turn")
        return {"result": {"archived_to": str(archived), "state_path": str(archived / "turn.log")}}

    monkeypatch.setattr(sessions, "_worker", worker)
    result = sessions.stop("worker")
    nested = cast(dict[str, object], cast(dict[str, object], result["runtime"])["result"])
    assert Path(str(nested["archived_to"])).is_dir()
    assert Path(str(nested["state_path"])).read_text() == "completed turn"
    assert Path(str(nested["archived_to"])).is_relative_to(Path(str(result["archive"])))


@pytest.mark.parametrize("liveness", [False, None, "absent"])
def test_saved_idle_state_cannot_make_a_dead_or_unverifiable_runner_ready(liveness: object, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, _ = setup(tmp_path, monkeypatch)
    original = sessions.start_session("worker", cwd=str(tmp_path), mode="headless")

    def status(record: AgentRecord, action: str, **_: object) -> dict[str, object]:
        assert action == "status"
        row: dict[str, object] = {"name": record.name, "status": "idle", "pending": 0}
        if liveness != "absent":
            row["runner_alive"] = liveness
        return {"result": {"agents": [row]}, "record": {"session_id": "native-thread"}}

    monkeypatch.setattr(sessions, "_worker", status)
    with pytest.raises(AgentDeliveryError, match="not alive|cannot confirm"):
        sessions.wait("worker", timeout=0)
    assert sessions.get("worker").token == original["token"]
    assert sessions.get("worker").lifecycle == "running"  # A failed probe never reaps state.


def test_live_idle_runner_remains_ready_when_only_its_presentation_is_lost(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, _ = setup(tmp_path, monkeypatch)
    original = sessions.start_session("worker", cwd=str(tmp_path), mode="headless")

    def status(record: AgentRecord, action: str, **_: object) -> dict[str, object]:
        assert action == "status" and record.token == original["token"]
        descriptor = os.open(tmp_path / "registry/locks/worker.lock", os.O_RDONLY)
        try:
            with pytest.raises(BlockingIOError):
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(descriptor)
        return {"result": {"agents": [{"name": record.name, "status": "idle", "pending": 0,
            "runner_alive": True, "window_alive": False, "presentation_degraded": True}]},
            "record": {"session_id": "native-thread"}}

    monkeypatch.setattr(sessions, "_worker", status)
    assert sessions.wait("worker", timeout=0)["token"] == original["token"]


@pytest.mark.parametrize("timeout", [float("nan"), float("inf"), -1.0, 31_536_001.0])
def test_invalid_wait_deadlines_are_refused_before_registry_access(timeout: float, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, _ = setup(tmp_path, monkeypatch)

    def no_load(_: str) -> AgentRecord:
        raise AssertionError("invalid deadline accessed the registry")

    monkeypatch.setattr(sessions, "_load", no_load)
    with pytest.raises(AgentDeliveryError, match="finite"):
        sessions.wait("worker", timeout=timeout)
    assert not (tmp_path / "registry").exists()


@pytest.mark.parametrize("output,since", [("tail", 9), ("all", 9), ("last", 9), ("since_turn", None)])
def test_invalid_turn_boundaries_are_refused_before_worker_dispatch(output: str, since: int | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _, calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless")
    calls.clear()
    with pytest.raises(AgentDeliveryError, match="requires"):
        sessions.read_session("worker", output=output, since_turn=since)
    assert not calls


def _fake_wrkslots(
    tmp_path: Path, slot_path: Path, behaviour: str = "ok",
    *, payload: dict[str, object] | None = None,
) -> Path:
    """A stand-in wrkslots that records its cwd and argv, then answers shell-command.

    ``payload`` is the Eden cases' exact reply (#3195
    agentctl-eden-slot-launch); the argv file still records the latest
    shell-command call, so a revive's replay is what a test reads next.
    """
    script = tmp_path / f"fake-wrkslots-{behaviour}"
    answers = {
        "ok": "printf '%s\\n' " + repr(json.dumps({"command": "exec boxed-shell", "slot_path": str(slot_path), "slot_type": "agent", "cwd": str(slot_path)})),
        "fail": "echo 'unknown slot s9' >&2; exit 3",
        "root": "printf '%s\\n' " + repr(json.dumps(
            {"command": "exec boxed-shell", "slot_path": str(slot_path), "slot_type": "agent", "cwd": str(slot_path), "isolation": "root"})),
        "junk": "echo 'not json'",
    }
    # `status` and `transfer-owner` (the owner binding after a slot launch) append to
    # owner-calls-BEHAVIOUR instead, so argv-BEHAVIOUR keeps the shell-command call.
    owner = (
        'owner_call=; previous=; slot=\n'
        'for argument in "$@"; do\n'
        '  case "$argument" in status|transfer-owner) [ -z "$owner_call" ] && owner_call=$argument ;; esac\n'
        '  [ "$previous" = --slot ] && slot=$argument\n'
        '  previous=$argument\n'
        'done\n'
        'if [ -n "$owner_call" ]; then\n'
        f'  printf \'%s\\n\' "$*" >> {str(tmp_path / f"owner-calls-{behaviour}")!r}\n'
        '  if [ "$owner_call" = status ]; then\n'
        f'    if [ -e {str(tmp_path / "status-refuse-once")!r} ]; then rm {str(tmp_path / "status-refuse-once")!r}; echo \'REFUSED: registry is being rebuilt\' >&2; exit 3; fi\n'
        f'    slot_type=agent; [ -e {str(tmp_path / "status-validate")!r} ] && slot_type=validate\n'
        '    printf \'{"active": [{"slot": "%s", "generation": 3, "agent": "slot-agent", "slot_type": "%s"}]}\\n\' "$slot" "$slot_type"\n'
        '    exit 0\n'
        '  fi\n'
        f'  if [ -e {str(tmp_path / "owner-refuse-once")!r} ]; then rm {str(tmp_path / "owner-refuse-once")!r}; echo \'REFUSED: owner generation not yet visible\' >&2; exit 3; fi\n'
        f'  if [ -e {str(tmp_path / "owner-busy")!r} ]; then echo \'REFUSED: config lock is busy\' >&2; exit 3; fi\n'
        f'  if [ -e {str(tmp_path / "owner-refuse")!r} ]; then echo \'REFUSED: slot s1 owner is live\' >&2; exit 3; fi\n'
        '  echo transferred\n'
        '  exit 0\n'
        'fi\n'
    )
    script.write_text(
        "#!/bin/sh\n"
        + owner
        + f"printf '%s\\n' \"$PWD\" \"$@\" > {str(tmp_path / f'argv-{behaviour}')!r}\n"
        + (answers[behaviour] if payload is None
           else "printf '%s\\n' " + repr(json.dumps(payload))) + "\n",
        encoding="utf-8",
    )
    script.chmod(0o755)
    return script


def _owner_calls(tmp_path: Path, behaviour: str) -> list[str]:
    path = tmp_path / f"owner-calls-{behaviour}"
    return path.read_text(encoding="utf-8").splitlines() if path.exists() else []


class _EdenLayout(NamedTuple):
    """One Eden slot as wrkslots lays it out: the mount sits outside the slot."""

    project: Path
    slot: Path
    mount: Path


def _eden_layout(tmp_path: Path, *, make_slot: bool = True, make_mount: bool = True) -> _EdenLayout:
    project = tmp_path / "project"
    slot = project / "worktrees/slots/eden-slot"
    mount = tmp_path / "mounts/eden-slot"
    project.mkdir(parents=True, exist_ok=True)
    (project / ".wrkslots.yml").write_text("schema: 2\nworktrees_dir: worktrees\n", encoding="utf-8")
    if make_slot:
        slot.mkdir(parents=True)
        (slot / ".wrkslots.yml").write_text("schema: 2\nworktrees_dir: worktrees\n", encoding="utf-8")
    if make_mount:
        mount.mkdir(parents=True)
    return _EdenLayout(project.resolve(), slot.resolve(), mount.resolve())


def _eden_payload(
    layout: _EdenLayout, isolation: str, *, alias: Path | None = None,
    slot_type: str = "agent",
) -> dict[str, object]:
    """The shell-command reply both wrkslots editions print for an Eden slot."""
    landing = alias if alias is not None else layout.mount
    line = (f"exec boxed-shell run eden-slot --slot-type {slot_type} --cwd {shlex.quote(str(landing))}"
            + (f" --checkout-alias {shlex.quote(str(alias))}" if alias is not None else "")
            + f" --isolation {isolation}")
    return {
        "command": line, "slot_path": str(layout.slot), "slot_type": slot_type,
        "isolation": isolation,
        "cwd": str(landing), "checkout": {"kind": "eden", "path": str(layout.mount)},
        "checkout_alias": None if alias is None else str(alias),
    }


@contextmanager
def _host_alias(tmp_path: Path) -> Iterator[Path]:
    """An existing empty host directory a /tmp refusal won't catch.

    Validation numbers its temp roots under a private directory, but a
    direct pytest run puts ``tmp_path`` under /tmp itself, where the
    lane refusal rightly bites. The alias then lives in a throwaway
    directory under the home directory, removed on the way out.
    """
    if not tmp_path.resolve().is_relative_to(Path("/tmp").resolve()):
        alias = tmp_path / "host-alias"
        alias.mkdir()
        yield alias.resolve()
        return
    with tempfile.TemporaryDirectory(prefix=".agentctl-eden-test-", dir=Path.home()) as held:
        alias = Path(held) / "host-alias"
        alias.mkdir()
        yield alias.resolve()


def _muse_slot_fake(
    fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch,
) -> tuple[list[tuple[str, str]], list[str]]:
    """Record the boxed shell and Muse's own launch form, session included.

    Muse runs its runtime directly with its sandbox off inside a userns
    box, which is a different client method from the plain pane launch;
    the second list names the panes that took that branch. Each launch
    pins a fresh process, as a revive's generations need.
    """
    entered: list[tuple[str, str]] = []
    boxed: list[str] = []

    def enter(pane_id: str, command_line: str, *, timeout: float = 30.0) -> int:
        assert timeout > 0
        entered.append((pane_id, command_line))
        return 4242

    monkeypatch.setattr(fake, "enter_slot_sandbox", enter, raising=False)
    original = fake.start_pane_agent

    def custom(
        name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
        on_observed: Callable[[CustomProcessIdentity], None] | None = None,
        hooks_trust: str | None = None,
        on_hooks_trust: object = None,
        on_hooks_trust_refused: object = None,
    ) -> CustomProcessIdentity:
        fake.custom_identity = replace(
            fake.custom_identity, pid=200 + fake.serial, starttime_ticks=200 + fake.serial)
        identity = original(
            name, kind, pane_id, arguments, timeout=timeout, on_observed=on_observed,
            hooks_trust=hooks_trust, on_hooks_trust=on_hooks_trust,
            on_hooks_trust_refused=on_hooks_trust_refused)
        conversation = (arguments[-1] if len(arguments) >= 2 and arguments[-2] == "resume"
                        else "muse-native")
        fake.infos[pane_id] = replace(
            fake.infos[pane_id], session_agent="muse", session_value=conversation)
        return identity

    def in_box(
        name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
        on_observed: Callable[[CustomProcessIdentity], None] | None = None,
        hooks_trust: str | None = None,
        on_hooks_trust: object = None,
        on_hooks_trust_refused: object = None,
    ) -> CustomProcessIdentity:
        boxed.append(pane_id)
        return custom(
            name, kind, pane_id, arguments, timeout=timeout, on_observed=on_observed,
            hooks_trust=hooks_trust, on_hooks_trust=on_hooks_trust,
            on_hooks_trust_refused=on_hooks_trust_refused)

    monkeypatch.setattr(fake, "start_pane_agent", custom)
    monkeypatch.setattr(fake, "start_pane_agent_in_box", in_box, raising=False)
    return entered, boxed


def _record_bind_delays(monkeypatch: pytest.MonkeyPatch) -> list[float]:
    """The bind retries' would-be delays (#1604), without sleeping them."""
    from agentctl import subagents as subagents_mod

    delays: list[float] = []
    original = subagents_mod._bind_retry_delay

    def delay(attempt: int, reason: str) -> float:
        delays.append(original(attempt, reason))
        return 0.0

    monkeypatch.setattr(subagents_mod, "_bind_retry_delay", delay)
    return delays


def test_slot_start_boxes_the_pane_before_the_harness(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    entered: list[tuple[str, str]] = []

    def enter(pane_id: str, command_line: str, *, timeout: float = 30.0) -> int:
        entered.append((pane_id, command_line))
        return 4242

    monkeypatch.setattr(fake, "enter_slot_sandbox", enter, raising=False)
    project = tmp_path / "project"
    project.mkdir()
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path)))
    status = sessions.start_session(
        "worker", cwd=str(tmp_path), slot="s1", slot_isolation="cgroup", slot_project=str(project)
    )
    assert [line for _pane, line in entered] == ["exec boxed-shell"]
    assert status["cwd"] == str(tmp_path)
    assert status["slot"] == "s1" and status["slot_isolation"] == "cgroup"
    assert status["slot_project"] == str(project.resolve())
    argv = (tmp_path / "argv-ok").read_text(encoding="utf-8").splitlines()
    assert Path(argv[0]).resolve() == project.resolve()
    assert argv[1:] == [
        "--project-root", str(project), "shell-command", "s1", "--isolation", "cgroup", "--format", "json",
    ]
    # The fake anchors the harness at pid 300; that process becomes the slot's owner.
    anchor = status["harness_identity"]
    assert isinstance(anchor, dict) and anchor["pid"] == 300
    assert status["slot_owner"] == {"slot": "s1", "action": "transferred", "owner_pid": 300, "generation": 3}
    calls = _owner_calls(tmp_path, "ok")
    assert len(calls) == 2 and calls[1].endswith(
        "transfer-owner s1 --agent slot-agent --owner-pid 300 --expected-generation 3"
    ), calls


@pytest.mark.parametrize("refusal", ["once", "permanent", "busy"])
def test_slot_bind_retries_transient_refusals_and_records_an_owed_bind(
    refusal: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1604: one non-lock refusal ends bound with no operator step; a
    # permanent one keeps the running agent and persists the owed bind
    # status and doctor name, with the exact remedy; a busy lock keeps
    # its 2-second spacing.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    delays = _record_bind_delays(monkeypatch)

    def enter(pane_id: str, command_line: str, *, timeout: float = 30.0) -> int:
        return 4242

    monkeypatch.setattr(fake, "enter_slot_sandbox", enter, raising=False)
    project = tmp_path / "project"
    project.mkdir()
    marker = {"once": "owner-refuse-once", "permanent": "owner-refuse",
              "busy": "owner-busy"}[refusal]
    (tmp_path / marker).write_text("", encoding="utf-8")
    if refusal == "once":
        (tmp_path / "status-refuse-once").write_text("", encoding="utf-8")
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path)))
    status = sessions.start_session(
        "worker", cwd=str(tmp_path), slot="s1", slot_isolation="cgroup", slot_project=str(project)
    )
    assert status["lifecycle"] == "running"
    if refusal == "once":
        owner = status["slot_owner"]
        assert isinstance(owner, dict) and owner["action"] == "transferred"
        assert "slot_owner_owed" not in status
        assert delays == [2.0, 2.0] and len(_owner_calls(tmp_path, "ok")) == 4
        return
    assert delays == ([2.0, 2.0] if refusal == "busy" else [2.0, 4.0])
    assert len(_owner_calls(tmp_path, "ok")) == 4, "status plus three transfers"
    owed = status["slot_owner_owed"]
    assert isinstance(owed, dict) and owed["slot"] == "s1"
    assert owed["remedy"] == "agentctl rebind-slot worker"
    assert ("lock is busy" if refusal == "busy" else "owner is live") in str(owed["reason"])
    assert sessions.status("worker")["slot_owner_owed"] == owed
    report = sessions.doctor()
    assert report["clean"] is False
    rows = report["records"]
    assert isinstance(rows, list)
    row = next(item for item in rows if isinstance(item, dict) and item["name"] == "worker")
    findings = row["findings"]
    assert isinstance(findings, list) and "slot-owner-bind-owed" in findings
    assert row["slot_owner_owed"] == owed


def test_discovered_slot_project_finds_the_holding_root_never_the_slot_itself(tmp_path: Path) -> None:
    # #1140: discovery skips the slot directory's own config copy.
    from agentctl.subagents import discovered_slot_project

    project = tmp_path / "project"
    slot = project / "worktrees/slots/s1"
    slot.mkdir(parents=True)
    (slot / ".wrkslots.yml").write_text("schema: 2\nworktrees_dir: worktrees\n", encoding="utf-8")
    assert discovered_slot_project(slot) is None
    (project / ".wrkslots.yml").write_text("schema: 2\nworktrees_dir: worktrees\n", encoding="utf-8")
    assert discovered_slot_project(slot) == str(project.resolve())


def test_slot_start_refuses_a_project_that_is_the_slot_itself(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1140: starting from inside the slot without --slot-project used to
    # record the slot as its own project; revive then double-nested.
    sessions, _fake, _calls = setup(tmp_path, monkeypatch)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path)))
    with pytest.raises(AgentDeliveryError, match="--slot-project must name the project root"):
        sessions.start_session("worker", cwd=str(tmp_path), slot="s1", slot_isolation="cgroup")


def test_slot_start_leaves_isolation_to_the_project_configuration(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from agentctl.subagents import _slot_shell_command

    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path / "slot")))
    line, slot_path, isolation, cwd, eden, slot_type = _slot_shell_command(
        "s2", isolation=None, project=str(tmp_path))
    assert (line, slot_path, isolation) == ("exec boxed-shell", str(tmp_path / "slot"), "userns")
    assert cwd == str(tmp_path / "slot") and eden is None and slot_type == "agent"
    argv = (tmp_path / "argv-ok").read_text(encoding="utf-8").splitlines()
    # Agentctl names no type, because the record is the one place
    # that knows it (#3132).
    assert argv[1:] == ["shell-command", "s2", "--format", "json"]


def test_slot_shell_command_judges_the_carried_type_without_weakening_3195(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3132 slot-type-launch, at the one call every route makes. A
    # manager that names a landing directory but no type is the
    # #3195-era pairing, whose omitted --slot-type defaulted to
    # agent and refused a mismatch, so its standing reply proves an
    # agent slot. A manager with no landing directory still meets
    # the #3195 refusal first, whatever type it claims, and a type
    # wrkslots doesn't hold is a bad reply rather than a launch.
    from agentctl.subagents import _slot_shell_command

    slot = tmp_path / "slot"
    slot.mkdir()
    base: dict[str, object] = {
        "command": "exec boxed-shell", "slot_path": str(slot), "cwd": str(slot),
    }
    cases: tuple[tuple[str, dict[str, object], str | None], ...] = (
        ("no-type", dict(base), None),
        ("unknown", {**base, "slot_type": "bogus"}, "unknown slot type 'bogus'"),
        ("number", {**base, "slot_type": 3}, "unknown slot type 3"),
        ("old-validate", {"command": "exec boxed-shell", "slot_path": str(slot),
                          "slot_type": "validate"},
         "named no landing directory; that slot manager predates #3195"),
        ("old-agent", {"command": "exec boxed-shell", "slot_path": str(slot)},
         "named no landing directory; that slot manager predates #3195"),
    )
    for name, payload, expected in cases:
        monkeypatch.setenv(
            "AGENTCTL_WRKSLOTS_BIN",
            str(_fake_wrkslots(tmp_path, slot, name, payload=payload)))
        if expected is None:
            assert _slot_shell_command("s2", isolation=None, project=str(tmp_path))[-1] == "agent"
        else:
            with pytest.raises(AgentDeliveryError, match=re.escape(expected)):
                _slot_shell_command("s2", isolation=None, project=str(tmp_path))


@pytest.mark.parametrize(
    "behaviour,isolation,expected",
    [
        ("fail", None, "wrkslots shell-command 's9' failed: unknown slot s9"),
        ("junk", None, "wrkslots shell-command 's9' returned invalid JSON"),
        ("ok", "namespace", "--slot-isolation must be userns, cgroup, or root"),
        ("root-agy", None, "--slot with root isolation supports claude, codex, muse, not 'agy'"),
    ],
)
def test_slot_failures_are_refused_before_registry_or_tab_creation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, behaviour: str, isolation: str | None, expected: str,
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    harness = "agy" if behaviour == "root-agy" else "codex"
    behaviour = "root" if behaviour == "root-agy" else behaviour
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path, behaviour)))
    project = tmp_path / "project"
    project.mkdir(exist_ok=True)
    with pytest.raises(AgentDeliveryError, match=re.escape(expected)):
        sessions.start_session("worker", cwd=str(tmp_path), harness=harness, slot="s9",
                               slot_isolation=isolation, slot_project=str(project))
    assert not (sessions.registry / "agents" / "worker").exists()
    assert fake.presentations == []


def test_eden_cgroup_muse_start_works_in_the_mount_not_the_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3195 agentctl-eden-slot-launch, the matrix's Muse cell: the mount
    # sits outside the slot and the caller stands elsewhere again, so
    # the pane, the record and its spec can only agree by each taking
    # the landing directory wrkslots named.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    entered, boxed = _muse_slot_fake(fake, monkeypatch)
    layout = _eden_layout(tmp_path)
    payload = _eden_payload(layout, "cgroup")
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN",
        str(_fake_wrkslots(tmp_path, layout.slot, "eden", payload=payload)))
    status = sessions.start_session(
        "worker", cwd=str(tmp_path), harness="muse",
        harness_args=("--approval-mode=never",), slot="eden-slot",
        slot_isolation="cgroup", slot_project=str(layout.project))
    assert status["lifecycle"] == "running" and status["harness"] == "muse"
    assert status["cwd"] == str(layout.mount)
    assert status["slot"] == "eden-slot" and status["slot_isolation"] == "cgroup"
    assert status["slot_project"] == str(layout.project)
    assert status["slot_path"] == str(layout.slot) and status["slot_checkout_alias"] is None
    pane = status["pane_id"]
    assert isinstance(pane, str)
    assert fake.infos[pane].cwd == str(layout.mount), "the tab itself opened at the mount"
    assert entered == [(pane, payload["command"])]
    # Cgroup has no view to enter differently: Muse takes its plain pane
    # launch and keeps its own sandbox, unlike the userns form.
    assert boxed == []
    assert [(name, kind) for name, kind, _pane, _args in fake.launched] == [("worker", "muse")]
    assert "--disable-sandbox" not in fake.launched[0][3]
    record = sessions.get("worker")
    assert record.adapter == "herdr-pane" and record.cwd == str(layout.mount)
    assert (record.slot_path, record.slot_checkout_alias) == (str(layout.slot), None)
    assert record.launch_spec is not None
    assert record.launch_spec["cwd"] == str(layout.mount)
    assert record.launch_spec["slot_path"] == str(layout.slot)
    assert record.launch_spec["slot_checkout_alias"] is None
    argv = (tmp_path / "argv-eden").read_text(encoding="utf-8").splitlines()
    assert Path(argv[0]).resolve() == layout.project
    assert argv[1:] == [
        "--project-root", str(layout.project), "shell-command", "eden-slot",
        "--isolation", "cgroup", "--format", "json",
    ]
    owner = status["slot_owner"]
    assert isinstance(owner, dict) and owner["action"] == "transferred"


@pytest.mark.parametrize("requested", [None, "root"])
def test_eden_root_refuses_before_a_record_or_a_tab(
    requested: str | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Configured root refuses just as explicit root does: the effective
    # isolation wrkslots reports is what agentctl judges.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    entered, _boxed = _muse_slot_fake(fake, monkeypatch)
    layout = _eden_layout(tmp_path)
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(
            tmp_path, layout.slot, "eden", payload=_eden_payload(layout, "root"))))
    with pytest.raises(AgentDeliveryError, match="root isolation can't enter one"):
        sessions.start_session(
            "worker", cwd=str(tmp_path), harness="muse",
            harness_args=("--approval-mode=never",), slot="eden-slot",
            slot_isolation=requested, slot_project=str(layout.project))
    assert not (sessions.registry / "agents" / "worker").exists()
    assert fake.presentations == [] and fake.launched == [] and entered == []


@pytest.mark.parametrize("missing", ["mount", "slot", "mount-behind-alias", "mount-file"])
def test_eden_start_refuses_a_missing_mount_slot_or_landing_before_anything(
    missing: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The Rust edition canonicalised these while Python resolved them
    # happily (#3195 agentctl-eden-slot-launch review), so a dead mount
    # used to fail in the pane. An alias standing empty on the host
    # doesn't cover for the checkout behind it either.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    entered, _boxed = _muse_slot_fake(fake, monkeypatch)
    layout = _eden_layout(
        tmp_path, make_slot=missing != "slot",
        make_mount=missing not in ("mount", "mount-behind-alias", "mount-file"))
    if missing == "mount-file":
        layout.mount.parent.mkdir(parents=True)
        layout.mount.write_text("not a mount\n", encoding="utf-8")
    expected = {
        "mount": "the slot's landing directory is not a directory",
        "slot": "slot directory is not a directory",
        "mount-behind-alias": "the Eden checkout is not a directory.*mount is missing or dead",
        "mount-file": "the slot's landing directory is not a directory",
    }[missing]
    with _host_alias(tmp_path) as alias:
        held = alias if missing == "mount-behind-alias" else None
        isolation = "userns" if held is not None else "cgroup"
        monkeypatch.setenv(
            "AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(
                tmp_path, layout.slot, "eden",
                payload=_eden_payload(layout, isolation, alias=held))))
        with pytest.raises(AgentDeliveryError, match=expected):
            sessions.start_session(
                "worker", cwd=str(tmp_path), harness="muse",
                harness_args=("--approval-mode=never",), slot="eden-slot",
                slot_isolation=isolation, slot_project=str(layout.project),
                slot_checkout_alias=None if held is None else str(held))
    assert not (sessions.registry / "agents" / "worker").exists()
    assert fake.presentations == [] and fake.launched == [] and entered == []


@pytest.mark.parametrize("spelling", ["plain", "double-slash", "symlinked-parent"])
def test_eden_alias_below_tmp_refuses_however_it_is_spelt(
    spelling: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The lexical check let //tmp/x through and never saw a symlinked
    # parent pointing in (#3195 agentctl-eden-slot-launch review).
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    layout = _eden_layout(tmp_path)
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(
            tmp_path, layout.slot, "eden", payload=_eden_payload(layout, "userns"))))
    if spelling == "symlinked-parent":
        link = tmp_path / "into-tmp"
        link.symlink_to("/tmp", target_is_directory=True)
        alias = str(link / "agentctl-eden-alias")
    else:
        alias = "/tmp/agentctl-eden-alias" if spelling == "plain" else "//tmp/agentctl-eden-alias"
    with pytest.raises(AgentDeliveryError, match="below /tmp isn't supported"):
        sessions.start_session(
            "worker", cwd=str(tmp_path), harness="muse",
            harness_args=("--approval-mode=never",), slot="eden-slot",
            slot_isolation="userns", slot_project=str(layout.project),
            slot_checkout_alias=alias)
    assert not (tmp_path / "argv-eden").exists(), "the refusal precedes the slot manager"
    assert not (sessions.registry / "agents" / "worker").exists()
    assert fake.presentations == []


@pytest.mark.parametrize("reply", ["slot-as-cwd", "mount-instead-of-alias", "other-alias", "no-path"])
def test_eden_start_refuses_a_reply_that_lands_the_lane_elsewhere(
    reply: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Defence in depth: the record carries what the caller asked for, so
    # a slot manager bug landing the lane in its slot -- the original
    # bug's shape -- shouldn't record a wrong cwd quietly.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    layout = _eden_layout(tmp_path)
    with _host_alias(tmp_path) as alias:
        asked = alias if reply in ("mount-instead-of-alias", "other-alias") else None
        payload = _eden_payload(
            layout, "userns" if asked is not None else "cgroup", alias=asked)
        if reply == "slot-as-cwd":
            payload["cwd"] = str(layout.slot)
        elif reply == "mount-instead-of-alias":
            payload["cwd"] = str(layout.mount)
        elif reply == "other-alias":
            payload["checkout_alias"] = str(layout.project)
        else:
            payload["checkout"] = {"kind": "eden"}
        monkeypatch.setenv(
            "AGENTCTL_WRKSLOTS_BIN",
            str(_fake_wrkslots(tmp_path, layout.slot, "eden", payload=payload)))
        with pytest.raises(AgentDeliveryError, match="returned invalid JSON"):
            sessions.start_session(
                "worker", cwd=str(tmp_path), harness="muse",
                harness_args=("--approval-mode=never",), slot="eden-slot",
                slot_isolation="userns" if asked is not None else "cgroup",
                slot_project=str(layout.project),
                slot_checkout_alias=None if asked is None else str(asked))
    assert not (sessions.registry / "agents" / "worker").exists()
    assert fake.presentations == []


@pytest.mark.parametrize("kind", ["git", "eden", "eden-alias", "eden-root"])
def test_a_validate_slot_refuses_a_lane_by_name_with_the_supported_routes(
    kind: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3132 slot-type-launch. Wrkslots now infers and carries the
    # type, so agentctl can say what the old mismatch couldn't: the
    # lifecycle won't let a bound lane finish, and here are the two
    # routes that stand. Git and Eden refuse alike, an alias doesn't
    # change it, and the validate refusal wins over root, since a
    # fresh agent slot is the answer either way. Nothing is created
    # and no owner call runs.
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    entered, _boxed = _muse_slot_fake(fake, monkeypatch)
    layout = _eden_layout(tmp_path)
    with _host_alias(tmp_path) as alias:
        if kind == "git":
            checkout = layout.slot
            payload: dict[str, object] = {
                "command": f"exec boxed-shell run eden-slot --slot-type validate --cwd {layout.slot}",
                "slot_path": str(layout.slot), "slot_type": "validate",
                "isolation": "cgroup", "cwd": str(layout.slot),
            }
            isolation, asked = "cgroup", None
        else:
            checkout = layout.mount
            isolation = "root" if kind == "eden-root" else "userns" if kind == "eden-alias" else "cgroup"
            asked = alias if kind == "eden-alias" else None
            payload = _eden_payload(layout, isolation, alias=asked, slot_type="validate")
        monkeypatch.setenv(
            "AGENTCTL_WRKSLOTS_BIN",
            str(_fake_wrkslots(tmp_path, layout.slot, "validate", payload=payload)))
        with pytest.raises(AgentDeliveryError) as refused:
            sessions.start_session(
                "worker", cwd=str(tmp_path), harness="muse",
                harness_args=("--approval-mode=never",), slot="eden-slot",
                slot_isolation=isolation, slot_project=str(layout.project),
                slot_checkout_alias=None if asked is None else str(asked))
    message = str(refused.value)
    assert message == (
        "slot 'eden-slot' is a validate slot, and agentctl binds lanes to agent slots only "
        "(#3132 slot-type-launch): a validate slot can't carry the handoff a plain stop "
        "requires, wrkslots doesn't salvage its work, and recycle refuses it, so a lane "
        "bound to one couldn't finish its own lifecycle. For a lane, create a fresh agent "
        "slot (wrkslots create NEW --slot-type agent ...) and start it with --slot NEW; an "
        "Eden lane needs cgroup isolation for Sapling work. To run a command in this "
        f"checkout instead, use wrkslots run eden-slot --slot-type validate --cwd {checkout} "
        "-- COMMAND"
    )
    assert not (sessions.registry / "agents" / "worker").exists()
    assert fake.presentations == [] and fake.launched == [] and entered == []
    assert _owner_calls(tmp_path, "validate") == []
    argv = (tmp_path / "argv-validate").read_text(encoding="utf-8").splitlines()
    assert "--slot-type" not in argv, "agentctl leaves the type to the record"


def test_the_owner_bind_moves_nothing_for_a_validate_status_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3132 defence in depth: a record written by hand or by an
    # older pairing can still name a validate slot, and the status
    # row the bind already reads carries the type.
    from agentctl.subagents import AgentRecord, _bind_launched_slot_owner

    sessions, fake, _calls = setup(tmp_path, monkeypatch)

    def enter(pane_id: str, command_line: str, *, timeout: float = 30.0) -> int:
        return 4242

    monkeypatch.setattr(fake, "enter_slot_sandbox", enter, raising=False)
    project = tmp_path / "project"
    project.mkdir()
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path)))
    sessions.start_session(
        "worker", cwd=str(tmp_path), slot="s1", slot_isolation="cgroup",
        slot_project=str(project))
    (tmp_path / "status-validate").write_text("", encoding="utf-8")
    loaded = AgentRecord.load(sessions.registry / "agents" / "worker" / "agent.json", "worker")
    outcome, purpose = _bind_launched_slot_owner(
        loaded, "s1", str(project.resolve()), sessions.registry)
    assert purpose is None
    assert outcome["action"] == "refused"
    assert "is a validate slot, and agentctl binds lanes to agent slots only" in str(outcome["reason"])
    assert "wrkslots run s1 --slot-type validate -- COMMAND" in str(outcome["reason"])
    calls = _owner_calls(tmp_path, "ok")
    assert len(calls) == 3 and calls[-1].endswith("status --slot s1 --format json"), calls


def test_slot_help_names_eden_the_landing_directory_and_muse_root(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(SystemExit) as exited:
        cli.main(["start", "--help"])
    assert exited.value.code == 0
    shown = " ".join(capsys.readouterr().out.split())
    assert "plain-worktree, image-backed, or Eden" in shown
    assert "an Eden slot's mount (its alias with --slot-checkout-alias)" in shown
    assert "claude, codex and muse only, and never an Eden slot" in shown
    assert "wrkslots agent slot" in shown
    assert "a validate slot refuses by name with the routes that stand" in shown
    assert "the agent's cwd is the slot directory." not in shown


def test_slot_needs_wrkslots_and_slot_options_need_slot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sessions, _fake, _calls = setup(tmp_path, monkeypatch)
    monkeypatch.delenv("AGENTCTL_WRKSLOTS_BIN", raising=False)
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    with pytest.raises(AgentDeliveryError, match="needs a wrkslots executable"):
        sessions.start_session("worker", cwd=str(tmp_path), slot="s1")
    with pytest.raises(AgentDeliveryError, match="needs the Rust edition"):
        sessions.start_session("worker", cwd=str(tmp_path), mode="headless", slot="s1")
    assert cli.main(["--registry", str(sessions.registry), "start", "w", "--cwd", str(tmp_path),
                     "--slot-isolation", "userns"]) != 0


def test_root_slot_starts_the_harness_behind_the_relay(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Root isolation: the boxed harness line runs in the pane and agentctl owns the record."""
    from agentctl.client import CustomProcessIdentity

    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    identity = CustomProcessIdentity(
        version=1, boot_id="00000000-0000-4000-8000-000000000000", pid=4242,
        starttime_ticks=7, executable_device=1, executable_inode=2,
    )
    launched: list[tuple[str, str, str]] = []

    def start_relay(kind: str, pane_id: str, line: str, *, timeout: float = 30.0,
                    on_observed: object = None, hooks_trust: str | None = None,
                    on_hooks_trust: object = None,
                    on_hooks_trust_refused: object = None) -> CustomProcessIdentity:
        launched.append((kind, pane_id, line))
        assert callable(on_observed)
        on_observed(identity)
        return identity

    monkeypatch.setattr(fake, "start_relay_agent", start_relay, raising=False)
    monkeypatch.setattr(fake, "_harness_executable", lambda kind: f"/opt/bin/{kind}", raising=False)
    monkeypatch.setattr(fake, "enter_slot_sandbox", lambda *a, **k: pytest.fail("no boxed shell"), raising=False)
    checked: list[CustomProcessIdentity | None] = []
    monkeypatch.setattr(fake, "verify_relay_harness",
                        lambda pane, expected: checked.append(expected), raising=False)
    monkeypatch.setattr(fake, "explain_agent", lambda pane: ("codex", "idle"), raising=False)
    reports: list[tuple[str, str]] = []
    def report(pane: str, kind: str, state: str) -> None:
        # Like Herdr: a reported pane is listed as that agent kind.
        reports.append((kind, state))
        fake.infos[pane] = replace(fake.infos[pane], agent=kind, status=state)

    monkeypatch.setattr(fake, "report_pane_agent", report, raising=False)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path, "root")))
    holding = tmp_path / "project"
    holding.mkdir()
    status = sessions.start_session("worker", cwd=str(tmp_path), harness="codex", slot="s1",
                                    slot_project=str(holding))
    assert status["lifecycle"] == "running" and status["agent_status"] == "idle"
    assert checked and all(item == identity for item in checked)
    assert reports and reports[-1] == ("codex", "idle")
    assert [(kind, line) for kind, _pane, line in launched] == [("codex", "exec boxed-shell")]
    argv = (tmp_path / "argv-root").read_text(encoding="utf-8").splitlines()
    assert argv[argv.index("--") + 1] == "/opt/bin/codex"
    record = json.loads((sessions.registry / "agents" / "worker" / "agent.json").read_text(encoding="utf-8"))
    assert record["adapter"] == "herdr-relay" and record["pane_reported_by_agentctl"] is True
    assert record["custom_process_identity"]["pid"] == 4242
    # REGRESSION 2026-10-25 (host-a): root slots kept owner null, so finished ones were
    # judged only by agent name and refused removal. The relayed program now owns the slot.
    assert status["slot_owner"] == {
        "slot": "s1", "action": "transferred", "owner_pid": 4242, "generation": 3,
    }
    project = str(holding.resolve())
    assert _owner_calls(tmp_path, "root") == [
        f"--project-root {project} --wait-lock 30 status --slot s1 --format json",
        f"--project-root {project} --wait-lock 30 transfer-owner s1 --agent slot-agent "
        "--owner-pid 4242 --expected-generation 3",
    ]
    # A refusal keeps the running launch and says why.
    (tmp_path / "owner-refuse").write_text("", encoding="utf-8")
    from agentctl.subagents import AgentRecord, _bind_launched_slot_owner

    delays = _record_bind_delays(monkeypatch)
    loaded = AgentRecord.load(sessions.registry / "agents" / "worker" / "agent.json", "worker")
    assert _bind_launched_slot_owner(loaded, "s1", project, sessions.registry) == ({
        "slot": "s1", "action": "refused", "owner_pid": 4242,
        "reason": "transfer-owner refused: REFUSED: slot s1 owner is live",
    }, None)
    assert delays == [2.0, 4.0], "a permanent refusal backs off, bounded (#1604)"


def test_explain_agent_parses_herdr_screen_rule_verdicts() -> None:
    outputs = iter([
        CompletedProcess([], 0, "agent: codex\nstate: working\nmanifest: bundled\nrule: x\n", ""),
        CompletedProcess([], 0, "agent: claude\nstate: sleeping\n", ""),
        CompletedProcess([], 1, "", "agent_not_found"),
    ])
    client = HerdrClient(run=lambda *args, **kwargs: next(outputs))
    assert client.explain_agent("w1:p1") == ("codex", "working")
    assert client.explain_agent("w1:p1") == ("claude", "unknown")
    with pytest.raises(Exception, match="agent_not_found"):
        client.explain_agent("w1:p1")


def test_relay_records_round_trip_and_admit_only_relay_harnesses(tmp_path: Path) -> None:
    from agentctl.client import CustomProcessIdentity

    identity = CustomProcessIdentity(
        version=1, boot_id="00000000-0000-4000-8000-000000000000", pid=4242,
        starttime_ticks=7, executable_device=1, executable_inode=2,
    )
    record = AgentRecord("w", "t", "codex", str(tmp_path), 1.0, adapter="herdr-relay",
                         pane_id="w1:p1", lifecycle="running", custom_process_identity=identity)
    path = tmp_path / "agent.json"
    for harness, accepted in (("codex", True), ("claude", True), ("muse", True), ("agy", False)):
        document = {**record.to_document(), "harness": harness}
        path.write_text(json.dumps(document), encoding="utf-8")
        path.chmod(0o600)
        if accepted:
            loaded = AgentRecord.load(path, "w")
            assert (loaded.adapter, loaded.custom_process_identity) == ("herdr-relay", identity)
        else:
            with pytest.raises(AgentDeliveryError):
                AgentRecord.load(path, "w")


def test_profiles_come_from_the_registry_project_when_cwd_has_none(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    _write_profiles(project, {"local": {
        "harness": "codex", "mode": "interactive", "reasoning_effort": "medium",
        "argv": ["--yolo"],
    }})
    slot = tmp_path / "worktrees" / "slot-a"
    slot.mkdir(parents=True)
    registry = project / ".agentctl"
    assert configuration_root(slot, registry) == project.resolve()
    assert cli.main(["profiles", "--cwd", str(slot), "--registry", str(registry)]) == 0
    listed = json.loads(capsys.readouterr().out)
    assert listed["path"] == str(project.resolve() / ".agentctl" / "profiles.json")
    assert [item["name"] for item in listed["profiles"]] == ["local"]

    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    fake = FakeManagedClient()
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    assert cli.main([
        "start", "worker", "--cwd", str(slot), "--registry", str(registry),
        "--profile", "local",
    ]) == 0
    capsys.readouterr()
    assert len(fake.launched) == 1
    record = json.loads((registry / "agents" / "worker" / "agent.json").read_text(encoding="utf-8"))
    assert record["cwd"] == str(slot.resolve())


def test_cwd_profiles_win_and_missing_profiles_name_both_paths(tmp_path: Path) -> None:
    project = tmp_path / "project"
    project.mkdir()
    _write_profiles(project, {"local": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"]}})
    other = tmp_path / "other"
    other.mkdir()
    _write_profiles(other, {"own": {"harness": "claude", "mode": "interactive"}})
    registry = project / ".agentctl"
    assert configuration_root(other, registry) == other.resolve()

    bare = tmp_path / "bare"
    bare.mkdir()
    unconfigured = tmp_path / "unconfigured" / ".agentctl"
    with pytest.raises(AgentDeliveryError, match="nor beside the registry"):
        configuration_root(bare, unconfigured)
    assert configuration_root(bare, unconfigured, absent_ok=True) == bare.resolve()
    # A registry not named .agentctl lends no profiles, as for workspace policy.
    assert configuration_root(bare, project / "registry", absent_ok=True) == bare.resolve()
    with pytest.raises(AgentDeliveryError, match="profile config does not exist"):
        load_profiles(configuration_root(bare, project / "registry"))


def _cli_stop_recovery_argv(stderr: str) -> list[str]:
    commands = [line.removeprefix("Recovery command: ") for line in stderr.splitlines()
                if line.startswith("Recovery command: ")]
    assert len(commands) == 1
    return shlex.split(commands[0])


@pytest.mark.parametrize("edition", ["primary", "legacy"])
@pytest.mark.parametrize("suffix_globals", [False, True])
@pytest.mark.parametrize("case", ["unknown", "missing-token-value", "bad-value"])
def test_stop_refusal_parser_context_keeps_parsed_globals_without_registry_access(
    edition: str, suffix_globals: bool, case: str, tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    registry = tmp_path / "registry space's $(literal)"
    binary = "--herdr path's $(literal)"
    selected = ["--registry=" + str(registry), "--herdr-bin=" + binary]
    prefix = ["--registry=unused-registry", "--herdr-bin=unused-herdr"] if suffix_globals else selected
    options = selected if suffix_globals else []
    if case == "unknown":
        invalid = ["--unknown-stop-option"]
    elif case == "missing-token-value":
        invalid = ["--expected-token"]
    elif edition == "primary":
        invalid = ["--recover-legacy-adoption=unexpected-value"]
    else:
        invalid = ["--ready-timeout=not-a-number"]

    def no_client(**_kwargs: object) -> HerdrClient:
        raise AssertionError("syntax failure must not allocate a runtime client")

    monkeypatch.setattr(cli, "HerdrClient", no_client)
    monkeypatch.setattr(legacy_cli, "HerdrClient", no_client)
    run = cli.main if edition == "primary" else legacy_cli.main
    with pytest.raises(SystemExit) as error:
        run([*prefix, "stop", "worker", *options, *invalid])
    assert error.value.code == 2
    captured = capsys.readouterr()
    assert "usage:" in captured.err and ": error:" in captured.err
    assert _cli_stop_recovery_argv(captured.err) == [
        "agentctl", "--registry=" + str(registry), "--herdr-bin=" + binary, "doctor",
    ]
    assert not registry.exists() and captured.out == ""


@pytest.mark.parametrize("edition", ["primary", "legacy"])
def test_stop_refusal_missing_name_keeps_usage_status_and_selected_registry(
    edition: str, tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    registry = tmp_path / "unused-registry"
    run = cli.main if edition == "primary" else legacy_cli.main
    if edition == "primary":
        with pytest.raises(SystemExit) as error:
            run(["--registry", str(registry), "stop"])
        assert error.value.code == 2
    else:
        assert run(["--registry", str(registry), "stop"]) == 2
    captured = capsys.readouterr()
    assert _cli_stop_recovery_argv(captured.err) == [
        "agentctl", "--registry=" + str(registry), "--herdr-bin=herdr", "doctor",
    ]
    assert not registry.exists() and captured.out == ""


@pytest.mark.parametrize("edition", ["primary", "legacy"])
def test_stop_refusal_parser_does_not_treat_a_literal_stop_as_the_command(
    edition: str, capsys: pytest.CaptureFixture[str],
) -> None:
    run = cli.main if edition == "primary" else legacy_cli.main
    with pytest.raises(SystemExit) as error:
        run(["--registry=stop", "send", "worker", "--unknown-option"])
    assert error.value.code == 2
    assert "Recovery command:" not in capsys.readouterr().err


@pytest.mark.parametrize("edition", ["primary", "legacy"])
@pytest.mark.parametrize("error,status", [
    (HerdrUnavailable(), 69), (AgentDeliveryError("  "), 75), (AgentCtlError(), 1),
    (ValueError(), 2), (TypeError(), 2), (OSError(), 2),
    (AgentPending("", message_id="pending", artifact="pending.json"), 75),
    (AgentPossiblySubmitted("", message_id="uncertain", artifact="uncertain.json"), 76),
])
def test_stop_refusal_empty_errors_keep_all_exit_statuses_and_queue_outcomes(
    edition: str, error: BaseException, status: int, tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    class RefusingBackend:
        def stop(self, _name: str, **_options: object) -> dict[str, object]:
            raise error

    backend = RefusingBackend()
    monkeypatch.setattr(cli, "Sessions", lambda *_args, **_kwargs: backend)
    monkeypatch.setattr(legacy_cli, "ManagedAgents", lambda *_args, **_kwargs: backend)
    run = cli.main if edition == "primary" else legacy_cli.main
    registry = tmp_path / "unused-registry"
    assert run(["--registry", str(registry), "stop", "worker"]) == status
    captured = capsys.readouterr()
    assert "stop refused without a reason" in captured.err
    assert _cli_stop_recovery_argv(captured.err)[3:] == ["doctor"]
    if isinstance(error, (AgentPending, AgentPossiblySubmitted)):
        outcome = json.loads(captured.out)
        assert outcome["outcome"] == error.outcome
        # #2874: a pending prompt still in its queue is not safe to resend under a new id.
        assert outcome["safe_to_retry"] is (isinstance(error, AgentPending) and not error.still_queued)
        assert outcome["still_queued"] is (isinstance(error, AgentPending) and error.still_queued)
    else:
        assert captured.out == ""
    assert not registry.exists()


def test_stop_refusal_headless_unavailable_keeps_record_and_prints_doctor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    sessions.start_session("worker", cwd=str(tmp_path), mode="headless", backend="tmux")
    before = (sessions.registry / "agents/worker/agent.json").read_bytes()

    def unavailable(_record: AgentRecord, _action: str, **_options: object) -> dict[str, object]:
        raise HerdrUnavailable("headless worker control unavailable")

    monkeypatch.setattr(sessions, "_worker", unavailable)
    monkeypatch.setattr(cli, "Sessions", lambda *_args, **_kwargs: sessions)
    assert cli.main(["--registry", str(sessions.registry), "stop", "worker"]) == 69
    captured = capsys.readouterr()
    assert "headless worker control unavailable" in captured.err
    assert _cli_stop_recovery_argv(captured.err)[3:] == ["doctor"]
    assert (sessions.registry / "agents/worker/agent.json").read_bytes() == before and fake.closed == []


def _profile_resume_setup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, harness: str,
    *, argv: tuple[str, ...] = (),
) -> tuple[Sessions, FakeManagedClient]:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    bypass = {
        "claude": "--dangerously-skip-permissions",
        "codex": "--dangerously-bypass-approvals-and-sandbox",
        "muse": "--approval-mode=never",
    }[harness]
    argv = (*argv, bypass) if bypass not in argv else argv
    _write_profiles(tmp_path, {"owner-policy": {
        "harness": harness, "mode": "interactive", "model": "chosen-model",
        "reasoning_effort": "high", "argv": list(argv),
        "env": {"TAB_SETTING": "owner value"},
    }})
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    return sessions, fake


def _profile_resume_native_report(
    fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch, harness: str,
    value: str, *, provider: str | None = None,
) -> None:
    if harness == "muse":
        original_custom = fake.start_pane_agent

        def custom(
            name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *,
            timeout: float, on_observed: Callable[[CustomProcessIdentity], None] | None = None,
            hooks_trust: str | None = None,
            on_hooks_trust: object = None,
            on_hooks_trust_refused: object = None,
        ) -> CustomProcessIdentity:
            identity = original_custom(name, kind, pane_id, arguments,
                timeout=timeout, on_observed=on_observed, hooks_trust=hooks_trust,
                on_hooks_trust=on_hooks_trust, on_hooks_trust_refused=on_hooks_trust_refused)
            fake.infos[pane_id] = replace(fake.infos[pane_id],
                session_agent=provider or kind, session_value=value)
            return identity

        monkeypatch.setattr(fake, "start_pane_agent", custom)
    else:
        original_native = fake.start_agent

        def native(
            name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
        ) -> None:
            original_native(name, kind, pane_id, arguments, timeout=timeout)
            fake.infos[pane_id] = replace(fake.infos[pane_id],
                session_agent=provider or kind, session_value=value)

        monkeypatch.setattr(fake, "start_agent", native)


@pytest.mark.parametrize("harness,raw,expected", [
    ("codex", "--ask-for-approval=never", (
        "resume", "selected-conversation", "--no-alt-screen", "--model", "chosen-model",
        "--config", "model_reasoning_effort=high", "--ask-for-approval=never",
        "--dangerously-bypass-approvals-and-sandbox",
    )),
    ("claude", "--dangerously-skip-permissions", (
        "--resume", "selected-conversation", "--model", "chosen-model", "--effort", "high",
        "--dangerously-skip-permissions",
    )),
    ("muse", "--image=profile attachment.png", (
        "--model", "chosen-model", "--reasoning-effort", "high",
        "--image=profile attachment.png", "--approval-mode=never", "--disable-sandbox",
        "resume", "selected-conversation",
    )),
])
def test_profile_resume_cli_preserves_policy_and_boxes_the_selected_native_launch(
    harness: str, raw: str, expected: tuple[str, ...], tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, harness, argv=(raw,))
    _profile_resume_native_report(fake, monkeypatch, harness, "selected-conversation")
    slot_path = tmp_path / "slots" / "worker"
    slot_path.mkdir(parents=True)
    entered: list[tuple[str, str]] = []

    def slot_shell(
        slot: str, *, isolation: str | None, project: str, explicit_project: bool = False,
        registry: object = None,
        checkout_alias: str | None = None,
    ) -> tuple[str, str, str, str, str | None, str]:
        assert slot == "worker-slot" and isolation == "userns"
        assert project == str(tmp_path) and explicit_project
        return "exec boxed-shell", str(slot_path), "userns", str(slot_path), None, "agent"

    def enter(pane_id: str, command_line: str, *, timeout: float) -> int:
        assert fake.launched == [] and timeout > 0
        entered.append((pane_id, command_line))
        return 4242

    monkeypatch.setattr("agentctl.subagents._slot_shell_command", slot_shell)
    monkeypatch.setattr(fake, "enter_slot_sandbox", enter, raising=False)
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy", "--resume", "selected-conversation",
        "--slot", "worker-slot", "--slot-isolation", "userns", "--slot-project", str(tmp_path),
    ]) == 0
    captured = capsys.readouterr()
    result = json.loads(captured.out)
    record = sessions.get("worker")
    assert fake.launched == [("worker", harness, "w1:p1", expected)]
    assert record.arguments == list(expected) and "--session-id" not in record.arguments
    assert record.profile == "owner-policy" and record.model == "chosen-model"
    assert record.reasoning_effort == "high" and record.cwd == str(slot_path)
    assert record.slot == "worker-slot" and record.slot_project == str(tmp_path)
    assert record.slot_isolation == "userns" and entered == [("w1:p1", "exec boxed-shell")]
    assert fake.infos["w1:p1"].cwd == str(slot_path)
    assert fake.environments == [("TAB_SETTING=owner value",)]
    assert record.environment_names == ["TAB_SETTING"] and "owner value" not in captured.out
    assert record.resume == "selected-conversation"
    assert record.native_session == {
        "schema": "agentctl-native-session/v1", "agent": harness,
        "value": "selected-conversation", "source": "asserted",
    }
    assert result["native_session"] == record.native_session
    # #1158: a Muse launch without the question kill flag warns on stderr.
    expected_err = (
        ""
        if harness != "muse"
        else f"agentctl: warning: worker: this launch {blocking_question_warning('muse', ())}\n"
    ) + (
        'agentctl: warning: no managed_by edge could be proved from process ancestry '
        'for "worker"; it answers to the designated coordinator unless a manager is '
        'recorded with --managed-by NAME or `agentctl manage worker --by NAME`\n'
    )
    assert result["lifecycle"] == "running" and captured.err == expected_err


@pytest.mark.parametrize("harness", ["codex", "claude", "muse"])
@pytest.mark.parametrize("mismatch", ["conversation", "provider"])
def test_profile_resume_cli_refuses_wrong_native_reports_before_initial_instructions(
    harness: str, mismatch: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, harness)
    _profile_resume_native_report(fake, monkeypatch, harness,
        "other-conversation" if mismatch == "conversation" else "selected-conversation",
        provider="other-provider" if mismatch == "provider" else None)
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy", "--resume", "selected-conversation",
        "--brief", "must never arrive",
    ]) == 75
    captured = capsys.readouterr()
    assert "different native" in captured.err and captured.out == ""
    record = sessions.get("worker")
    assert record.lifecycle == "launch_failed" and record.profile == "owner-policy"
    assert record.native_session is not None and record.native_session["value"] == "selected-conversation"
    assert record.session_agent is None and record.session_value is None
    assert fake.submitted == [] and fake.closed == []
    assert "--session-id" not in record.arguments


@pytest.mark.parametrize("harness,argv", [
    ("codex", ("resume", "other-conversation")),
    ("muse", ("resume", "other-conversation")),
    ("claude", ("--resume=other-conversation",)),
    ("claude", ("--session-id=other-conversation",)),
    ("claude", ("--fork-session",)),
])
def test_profile_resume_cli_rejects_duplicate_raw_conversation_selectors_before_effects(
    harness: str, argv: tuple[str, ...], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, harness, argv=argv)
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy", "--resume", "selected-conversation",
    ]) == 75
    captured = capsys.readouterr()
    assert "resume" in captured.err and captured.out == ""
    assert not sessions.registry.exists() and fake.environments == [] and fake.launched == []


@pytest.mark.parametrize("override", [
    ("--mode=interactive",), ("--harness=codex",), ("--model=other-model",),
    ("--reasoning-effort=low",), ("--harness-arg=--other-flag",), ("--env=OTHER_SETTING=1",),
])
def test_profile_resume_cli_keeps_other_explicit_launch_settings_in_conflict(
    override: tuple[str, ...], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, "codex")
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy", "--resume", "selected-conversation", *override,
    ]) == 2
    captured = capsys.readouterr()
    assert "--profile conflicts" in captured.err and override[0].split("=", 1)[0] in captured.err
    assert "--resume" not in captured.err and captured.out == ""
    assert not sessions.registry.exists() and fake.environments == [] and fake.launched == []


@pytest.mark.parametrize("harness", ["codex", "claude", "muse"])
def test_profile_resume_cli_refuses_an_already_registered_native_conversation_before_allocation(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, harness)
    _profile_resume_native_report(fake, monkeypatch, harness, "selected-conversation")
    arguments = [
        "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy", "--resume", "selected-conversation",
    ]
    assert cli.main(["start", "first", *arguments]) == 0
    capsys.readouterr()
    original = (sessions.registry / "agents/first/agent.json").read_bytes()
    assert cli.main(["start", "second", *arguments]) == 75
    captured = capsys.readouterr()
    assert "already registered as 'first'" in captured.err and captured.out == ""
    assert len(fake.launched) == 1 and len(fake.environments) == 1 and fake.submitted == []
    assert not (sessions.registry / "agents" / "second").exists()
    assert (sessions.registry / "agents/first/agent.json").read_bytes() == original


@pytest.mark.parametrize("harness", ["codex", "muse"])
def test_profile_resume_cli_keeps_headless_resume_out_of_scope(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    # Only muse headless profiles may declare an effort; a codex headless
    # profile therefore declares none and hits the effort gate first.
    profile: dict[str, object] = {"harness": harness, "mode": "headless", "env": {}}
    if harness == "muse":
        profile["reasoning_effort"] = "medium"
    _write_profiles(tmp_path, {"headless": profile})
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    monkeypatch.setattr(Sessions, "_worker", lambda *_args, **_kwargs: pytest.fail("no worker dispatch"))
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "headless", "--resume", "selected-conversation",
    ]) == (75 if harness == "muse" else 2)
    captured = capsys.readouterr()
    expected = "headless start does not accept resume" if harness == "muse" else (
        "no reasoning effort declared"
    )
    assert expected in captured.err and captured.out == ""
    assert not sessions.registry.exists() and fake.environments == [] and fake.launched == []
    if harness == "codex":
        # Without a profile, a declared effort reaches the same scope refusal.
        assert cli.main([
            "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
            "--harness", "codex", "--mode", "headless", "--effort", "medium",
            "--resume", "selected-conversation",
        ]) == 75
        captured = capsys.readouterr()
        assert "headless start does not accept resume" in captured.err and captured.out == ""
        assert not sessions.registry.exists() and fake.environments == [] and fake.launched == []


def test_profile_resume_cli_keeps_agentcloud_as_a_rust_only_adapter(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    _write_profiles(tmp_path, {"cloud": _CLOUD_PROFILE})
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "cloud", "--resume", "selected-conversation",
    ]) == 2
    captured = capsys.readouterr()
    assert "only the Rust edition" in captured.err and "conflicts" not in captured.err
    assert not sessions.registry.exists() and fake.environments == [] and fake.launched == []


@pytest.mark.parametrize("harness", ["codex", "muse"])
def test_profile_resume_raw_only_selectors_remain_allowed_without_structured_resume(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    arguments = ("resume", "raw-conversation")
    validate_raw_harness_arguments(harness, arguments, label="raw-only")
    validate_structured_harness_argument_conflicts(harness, arguments, label="raw-only")
    with pytest.raises(AgentDeliveryError, match="structured resume selector"):
        validate_structured_harness_argument_conflicts(
            harness, arguments, label="structured", structured_resume=True,
        )
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, harness, argv=arguments)
    _profile_resume_native_report(fake, monkeypatch, harness, "raw-conversation")
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy",
    ]) == 0
    captured = capsys.readouterr()
    expected_err = (
        ""
        if harness != "muse"
        else f"agentctl: warning: worker: this launch {blocking_question_warning('muse', ())}\n"
    ) + (
        'agentctl: warning: no managed_by edge could be proved from process ancestry '
        'for "worker"; it answers to the designated coordinator unless a manager is '
        'recorded with --managed-by NAME or `agentctl manage worker --by NAME`\n'
    )
    launched = fake.launched[0][3]
    assert captured.err == expected_err and any(
        launched[index:index + 2] == arguments for index in range(len(launched) - 1)
    ) and permission_bypass_flag(harness, launched) is None
    record = sessions.get("worker")
    assert record.resume is None and record.native_session == {
        "schema": "agentctl-native-session/v1", "agent": harness,
        "value": "raw-conversation", "source": "observed",
    }


@pytest.mark.parametrize("resume", ["", "bad\0conversation"])
def test_profile_resume_cli_rejects_invalid_conversations_before_allocation(
    resume: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake = _profile_resume_setup(tmp_path, monkeypatch, "codex")
    assert cli.main([
        "start", "worker", "--cwd", str(tmp_path), "--registry", str(sessions.registry),
        "--profile", "owner-policy", "--resume", resume,
    ]) == 75
    captured = capsys.readouterr()
    assert "native session id must be nonempty and contain no NUL" in captured.err
    assert not sessions.registry.exists() and fake.environments == [] and fake.launched == []


def test_registry_discovery_walks_from_a_slot_to_the_harness_registry(tmp_path: Path) -> None:
    """#1169 slot-registry-discovery: from a nested Git worktree under a harness (a
    wrkslots slot: its own ``.git`` file, bind-mounted), the default registry resolves
    to the enclosing harness registry. The walk is lexical, so neither the worktree
    nor a mount boundary stops it; a Git-toplevel lookup would stop at the slot."""
    harness = tmp_path / "harness"
    registry = harness / ".agentctl"
    slot = harness / "worktrees" / "slots" / "slot1"
    deep = slot / "rs" / "agentctl" / "src"
    registry.mkdir(parents=True)
    deep.mkdir(parents=True)
    (slot / ".git").write_text("gitdir: ../elsewhere\n", encoding="utf-8")
    assert cli.resolve_registry(".agentctl", cwd=slot, environ={}, home=tmp_path) == str(registry)
    assert cli.resolve_registry(".agentctl", cwd=deep, environ={}, home=tmp_path) == str(registry)
    # The environment outranks discovery, and an explicit registry outranks both.
    elsewhere = str(tmp_path / "elsewhere" / ".agentctl")
    assert cli.resolve_registry(
        ".agentctl", cwd=slot, environ={"AGENTCTL_REGISTRY": elsewhere}) == elsewhere
    assert cli.resolve_registry(
        elsewhere, cwd=slot, environ={"AGENTCTL_REGISTRY": "/ignored"}) == elsewhere
    # An empty environment value is unset, so discovery still applies.
    assert cli.resolve_registry(
        ".agentctl", cwd=slot, environ={"AGENTCTL_REGISTRY": ""}, home=tmp_path) == str(registry)
    # No registry in any ancestor keeps the historical default.
    bare = tmp_path / "bare" / "sub"
    bare.mkdir(parents=True)
    assert cli.resolve_registry(".agentctl", cwd=bare, environ={}, home=tmp_path) == ".agentctl"


def test_registry_discovery_stops_before_the_home_directory(tmp_path: Path) -> None:
    """#1169: ~/.agentctl is the plugin home, never a project registry. A checkout
    under home keeps the historical default; a harness below home is still found."""
    home = tmp_path / "home"
    repo = home / "work" / "some-repo"
    project = home / "work" / "project"
    (home / ".agentctl").mkdir(parents=True)
    repo.mkdir(parents=True)
    (project / ".agentctl").mkdir(parents=True)
    assert cli.resolve_registry(".agentctl", cwd=repo, environ={}, home=home) == ".agentctl"
    assert cli.resolve_registry(
        ".agentctl", cwd=project / "sub", environ={}, home=home) == str(project / ".agentctl")


def test_registry_discovery_without_a_home_checks_only_the_working_directory(
    tmp_path: Path,
) -> None:
    """#1169: with HOME unset or empty there is no boundary to stop at, so discovery
    checks only the working directory instead of walking to the filesystem root."""
    outer = tmp_path / "outer"
    inner = outer / "inner"
    (outer / ".agentctl").mkdir(parents=True)
    inner.mkdir()
    assert cli.resolve_registry(".agentctl", cwd=inner, environ={}, home=None) == ".agentctl"
    (inner / ".agentctl").mkdir()
    assert cli.resolve_registry(
        ".agentctl", cwd=inner, environ={}, home=None) == str(inner / ".agentctl")


def test_start_records_purpose_from_brief_explicit_and_none(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1342: explicit purpose beats the brief's first line; no source, no key."""
    from agentctl.subagents import purpose_from_brief, resolve_purpose, validated_purpose

    assert validated_purpose("  fix the parser ") == "fix the parser"
    with pytest.raises(AgentDeliveryError):
        validated_purpose("two\nlines")
    assert purpose_from_brief("\n# Fix the parser\n\ndetails") == "Fix the parser"
    assert resolve_purpose("explicit", "slot", "brief") == "explicit"
    assert resolve_purpose(None, "slot purpose", "brief") == "slot purpose"
    assert resolve_purpose(None, None, None) is None

    sessions, _fake, _calls = setup(tmp_path, monkeypatch)
    result = sessions.start_session(
        "worker", cwd=str(tmp_path), harness="claude", brief="# Fix the parser\n\ndetails",
    )
    assert result["purpose"] == "Fix the parser", result
    record = sessions.get("worker")
    assert record.purpose == "Fix the parser"
    record.set_purpose(None)
    assert record.to_document().get("purpose") is None

    result = sessions.start_session(
        "worker2", cwd=str(tmp_path), harness="claude",
        brief="brief line", purpose="explicit purpose",
    )
    assert result["purpose"] == "explicit purpose", result

    result = sessions.start_session("worker3", cwd=str(tmp_path), harness="claude")
    assert result.get("purpose") is None, result


def test_registry_discovery_stops_at_a_symlinked_or_slashed_home(tmp_path: Path) -> None:
    """#1169: HOME spelled with a trailing slash, or through a symlink, still stops
    the walk: comparison is by resolved path."""
    home = tmp_path / "home"
    repo = home / "work" / "some-repo"
    (home / ".agentctl").mkdir(parents=True)
    repo.mkdir(parents=True)
    slashed = Path(str(home) + "/")
    assert cli.resolve_registry(".agentctl", cwd=repo, environ={}, home=slashed) == ".agentctl"
    alias = tmp_path / "home-alias"
    alias.symlink_to(home, target_is_directory=True)
    assert cli.resolve_registry(".agentctl", cwd=repo, environ={}, home=alias) == ".agentctl"


def test_registry_and_index_location_edges(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3049: a deleted cwd keeps explicit and environment registries,
    a nearer plugin-home link or file does not join or stop the walk,
    the bare spelling is unset, and no relative home derives an index."""
    here = Path.cwd()
    gone = tmp_path / "gone"
    gone.mkdir()
    os.chdir(gone)
    gone.rmdir()
    try:
        assert cli.resolve_registry(
            ".agentctl", environ={"AGENTCTL_REGISTRY": "/env/reg"}) == "/env/reg"
        assert cli.resolve_registry(".agentctl", environ={}) == ".agentctl"
        assert cli.resolve_registry("/given", environ={}) == "/given"
    finally:
        os.chdir(here)
    home, work = tmp_path / "home", tmp_path / "home" / "work"
    (home / ".agentctl").mkdir(parents=True)
    (work / ".agentctl").mkdir(parents=True)
    project = work / "project"
    project.mkdir()
    (project / ".agentctl").symlink_to(home / ".agentctl", target_is_directory=True)
    assert cli.resolve_registry(
        ".agentctl", cwd=project, environ={}, home=home) == str(work / ".agentctl")
    (project / ".agentctl").unlink()
    (project / ".agentctl").write_text("x")
    assert cli.resolve_registry(
        ".agentctl", cwd=project, environ={}, home=home) == str(work / ".agentctl")
    assert cli.resolve_registry(
        "./.agentctl", cwd=project, environ={}, home=home) == "./.agentctl"
    monkeypatch.delenv("AGENTCTL_CHAT_BRIDGE_INDEX", raising=False)
    monkeypatch.delenv("XDG_STATE_HOME", raising=False)
    for value in ("", "relative-home"):
        monkeypatch.setenv("HOME", value)
        assert Sessions._bridge_index_directory() is None


def _write_required_env_config(tmp_path: Path, document: dict[str, object]) -> Path:
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700, exist_ok=True)
    path = directory / "profiles.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    path.chmod(0o600)
    return path


def test_required_env_registry_and_profile_parse_and_check(tmp_path: Path) -> None:
    # #1429 launch-required-env: registry per-harness plus profile additions.
    _write_required_env_config(tmp_path, {
        "schema": "agentctl-profiles/v1",
        "required_env": {"codex": ["EXAMPLE_GATEWAY"]},
        "profiles": {
            "gw": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"],
                   "env": {"EXAMPLE_GATEWAY": "https://example.invalid"},
                   "required_env": ["EXAMPLE_EXTRA"]},
        },
    })
    _path, profiles, _ws = load_configuration(tmp_path)
    assert profiles["gw"].required_env == ("EXAMPLE_EXTRA",)
    assert profiles["gw"].public()["required_env"] == ["EXAMPLE_EXTRA"]
    registry, selected, all_profiles = required_env_for_launch(tmp_path, tmp_path / ".agentctl", "gw")
    assert registry == {"codex": ("EXAMPLE_GATEWAY",)}
    assert selected is not None and selected.name == "gw"
    # Profile env supplies the registry variable; its own addition is missing.
    with pytest.raises(AgentDeliveryError, match="EXAMPLE_EXTRA.*profile 'gw' required_env"):
        check_required_env("codex", effective_environment(selected.environment, {}),
                           registry_required=registry, profile=selected, profiles=all_profiles)
    # Present and nonempty passes; empty fails.
    check_required_env("codex", {"EXAMPLE_GATEWAY": "x", "EXAMPLE_EXTRA": "y"},
                       registry_required=registry, profile=selected, profiles=all_profiles)
    with pytest.raises(AgentDeliveryError, match="EXAMPLE_GATEWAY"):
        check_required_env("codex", {"EXAMPLE_GATEWAY": "", "EXAMPLE_EXTRA": "y"},
                           registry_required=registry, profile=selected, profiles=all_profiles)
    # A profile-less launch is refused by the registry alone, suggesting the profile.
    with pytest.raises(AgentDeliveryError, match=r"registry required_env.*--profile 'gw'"):
        check_required_env("codex", {}, registry_required=registry, profile=None, profiles=all_profiles)
    # No requirement for another harness; no config at all is backward compatible.
    check_required_env("claude", {}, registry_required=registry, profile=None, profiles=all_profiles)
    assert required_env_for_launch(tmp_path / "nowhere", tmp_path / "nowhere" / ".agentctl") == ({}, None, ())


def test_required_env_rejects_bad_shapes(tmp_path: Path) -> None:
    for document in (
        {"schema": "agentctl-profiles/v1", "required_env": {"codex": ["BAD-NAME"]}, "profiles": {}},
        {"schema": "agentctl-profiles/v1", "required_env": {"codex": ["EXAMPLE_GATEWAY", "EXAMPLE_GATEWAY"]}, "profiles": {}},
        {"schema": "agentctl-profiles/v1", "required_env": {"bogus": ["EXAMPLE_GATEWAY"]}, "profiles": {}},
        {"schema": "agentctl-profiles/v1", "profiles": {"w": {"harness": "codex", "mode": "interactive", "required_env": "EXAMPLE_GATEWAY"}}},
    ):
        _write_required_env_config(tmp_path, document)  # type: ignore[arg-type]
        with pytest.raises(AgentDeliveryError, match="required_env"):
            load_configuration(tmp_path)


def test_start_refuses_missing_required_env_and_launches_with_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_required_env_config(tmp_path, {
        "schema": "agentctl-profiles/v1",
        "required_env": {"codex": ["EXAMPLE_GATEWAY"]},
        "profiles": {"gw": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"],
                            "env": {"EXAMPLE_GATEWAY": "https://example.invalid"}}},
    })
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    monkeypatch.delenv("EXAMPLE_GATEWAY", raising=False)
    with pytest.raises(AgentDeliveryError, match="EXAMPLE_GATEWAY"):
        sessions.start_session("worker", cwd=str(tmp_path), harness="codex")
    assert fake.launched == []
    monkeypatch.setenv("EXAMPLE_GATEWAY", "https://example.invalid")
    result = sessions.start_session("worker", cwd=str(tmp_path), harness="codex")
    assert result["name"] == "worker"


def test_masked_profile_is_refused_at_launch_by_the_python_edition(tmp_path: Path) -> None:
    # #2163: the Python edition refuses masked_paths explicitly rather
    # than launching unmasked; listing still shows the declared masks.
    _write_profiles(tmp_path, {
        "trial": {"harness": "codex", "mode": "interactive", "reasoning_effort": "high",
                  "argv": ["--yolo"], "masked_paths": ["/off/limits"],
                  "unset_env": ["EXAMPLE_ROOT"]},
    })
    _path, profiles = load_profiles(tmp_path)
    assert profiles["trial"].masked_paths == ("/off/limits",)
    assert profiles["trial"].public()["masked_paths"] == ["/off/limits"]
    # cli.main reports a usage refusal as exit 2 with the reason on stderr.
    import io, contextlib
    stderr = io.StringIO()
    with contextlib.redirect_stderr(stderr):
        code = cli.main(["start", "trial-agent", "--cwd", str(tmp_path), "--profile", "trial"])
    assert code == 2
    assert "only the Rust edition" in stderr.getvalue()


def test_write_sandbox_profile_is_refused_at_launch_by_the_python_edition(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # #1205, caught by #3195: the key used to be unknown here, so the
    # loader warned once and the start ran unboxed. Only the Rust
    # edition derives the slot and coerces a configured root isolation,
    # and this one now refuses by name instead. It still parses and
    # lists the key, since a shared profiles file loads in both.
    import agentctl.profiles as profiles_module
    monkeypatch.setattr(profiles_module, "_warned_unknown_keys", False)
    _write_profiles(tmp_path, {
        "boxed": {"harness": "codex", "mode": "interactive", "reasoning_effort": "high",
                  "argv": ["--yolo"], "write_sandbox": True},
        "plain": {"harness": "codex", "mode": "interactive", "reasoning_effort": "high",
                  "argv": ["--yolo"], "write_sandbox": False},
    })
    _path, profiles = load_profiles(tmp_path)
    assert "does not know" not in capsys.readouterr().err
    assert profiles["boxed"].write_sandbox is True
    assert profiles["boxed"].public()["write_sandbox"] is True
    assert profiles["boxed"].public()["requires_edition"] == "rust"
    assert profiles["plain"].write_sandbox is False
    assert "write_sandbox" not in profiles["plain"].public()
    # cli.main reports a usage refusal as exit 2 with the reason on stderr.
    import io, contextlib
    stderr = io.StringIO()
    with contextlib.redirect_stderr(stderr):
        code = cli.main(["start", "boxed-agent", "--cwd", str(tmp_path), "--profile", "boxed"])
    assert code == 2
    assert "write_sandbox" in stderr.getvalue()
    assert "only the Rust edition" in stderr.getvalue()
    assert "unboxed" in stderr.getvalue()
    # The shape is judged as the Rust edition judges it.
    for label, profile, match in [
        ("bad", {"harness": "codex", "mode": "interactive", "argv": ["--yolo"],
                 "write_sandbox": "on"}, "write_sandbox must be true or false"),
        ("cloud", {**_CLOUD_PROFILE, "write_sandbox": True},
         "write_sandbox does not apply to agentcloud"),
    ]:
        root = tmp_path / label
        root.mkdir()
        _write_profiles(root, {"bad": profile})
        with pytest.raises(AgentDeliveryError, match=match):
            load_profiles(root)


def test_lean_profile_is_refused_at_launch_by_the_python_edition(tmp_path: Path) -> None:
    # #2322: only the Rust edition renders the coordinator-lean settings and hook,
    # so this edition refuses the launch rather than starting an unconfined agent.
    _write_profiles(tmp_path, {
        "lean": {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                 "argv": ["--dangerously-skip-permissions"],
                 "coordinator_lean": {"bash_timeout_seconds": 30}},
    })
    _path, profiles = load_profiles(tmp_path)
    assert profiles["lean"].coordinator_lean is True
    assert profiles["lean"].no_mcp_servers is True
    assert profiles["lean"].public()["requires_edition"] == "rust"
    import io, contextlib
    stderr = io.StringIO()
    with contextlib.redirect_stderr(stderr):
        code = cli.main(["start", "lean-agent", "--cwd", str(tmp_path), "--profile", "lean"])
    assert code == 2
    assert "coordinator_lean" in stderr.getvalue()
    other = tmp_path / "other"
    other.mkdir()
    _write_profiles(other, {
        "bad": {"harness": "codex", "mode": "interactive", "reasoning_effort": "high",
                "argv": ["--yolo"], "coordinator_lean": True},
    })
    with pytest.raises(AgentDeliveryError, match="only to harness claude"):
        load_profiles(other)


def test_command_guard_profile_is_refused_at_launch_by_the_python_edition(tmp_path: Path) -> None:
    # #2994: only the Rust edition renders the command-guard hook, so this
    # edition parses and reports the key and refuses the launch.
    _write_profiles(tmp_path, {
        "guarded": {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                    "argv": ["--dangerously-skip-permissions"],
                    "command_guard": {"protected_roots": [str(tmp_path)],
                                      "allowed_roots": [str(tmp_path / "mine")]}},
        "plain": {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                  "argv": ["--dangerously-skip-permissions"]},
    })
    _path, profiles = load_profiles(tmp_path)
    assert profiles["guarded"].command_guard is True
    assert profiles["guarded"].no_mcp_servers is False
    assert profiles["guarded"].public()["command_guard"] is True
    assert profiles["guarded"].public()["requires_edition"] == "rust"
    # #2999: the object form's roots parse and are reported here too.
    assert profiles["guarded"].command_guard_protected_roots == (str(tmp_path),)
    assert profiles["guarded"].public()["command_guard_allowed_roots"] == [str(tmp_path / "mine")]
    assert profiles["plain"].command_guard is False
    assert "command_guard" not in profiles["plain"].public()
    import io, contextlib
    stderr = io.StringIO()
    with contextlib.redirect_stderr(stderr):
        code = cli.main(["start", "guarded-agent", "--cwd", str(tmp_path), "--profile", "guarded"])
    assert code == 2
    assert "command_guard" in stderr.getvalue()
    for label, profile, match in [
        ("other", {"harness": "codex", "mode": "interactive", "reasoning_effort": "high",
                   "argv": ["--yolo"], "command_guard": True}, "only to harness claude"),
        ("bad", {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                 "argv": ["--dangerously-skip-permissions"], "command_guard": "on"},
         "true, false, or an object"),
        ("relative", {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                      "argv": ["--dangerously-skip-permissions"],
                      "command_guard": {"protected_roots": ["relative"]}},
         "absolute paths"),
        ("allowed", {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                     "argv": ["--dangerously-skip-permissions"],
                     "command_guard": {"allowed_roots": ["/data"]}},
         "needs protected_roots"),
    ]:
        root = tmp_path / label
        root.mkdir()
        _write_profiles(root, {"bad": profile})
        with pytest.raises(AgentDeliveryError, match=match):
            load_profiles(root)


def test_command_guard_legacy_record_without_a_launch_spec_is_refused(tmp_path: Path) -> None:
    # #2994: a legacy profile record never reaches the profile refresh,
    # so the Rust-only check must run on its own relaunch path too.
    from agentctl import revive
    from agentctl.subagents import ManagedAgents
    _write_profiles(tmp_path, {
        "guarded": {"harness": "claude", "mode": "interactive", "reasoning_effort": "high",
                    "argv": ["--dangerously-skip-permissions"], "command_guard": True},
    })
    record = AgentRecord(
        name="worker", token="t", harness="claude", cwd=str(tmp_path.resolve()),
        created_at=0.0, lifecycle="running", profile="guarded",
        reasoning_effort="high",
        arguments=["--effort", "high", "--dangerously-skip-permissions"],
    )
    assert record.launch_spec is None
    manager = ManagedAgents(cast(HerdrClient, FakeManagedClient()), tmp_path / "registry")
    with pytest.raises(AgentDeliveryError, match="command_guard"):
        revive._policy(manager, record)


def test_shared_profiles_merge_local_fields_and_dead_models_refuse(tmp_path: Path) -> None:
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    (tmp_path / "agentctl-profiles.json").write_text(json.dumps({
        "schema": "agentctl-profiles/v1", "profiles": {"lane": {
            "harness": "codex", "mode": "interactive",
            "model": "shared-model", "argv": ["--yolo"]}}}), encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="not tracked"):
        load_profiles(tmp_path)
    subprocess.run(["/usr/bin/git", "-C", str(tmp_path), "add",
                    "agentctl-profiles.json"], check=True)
    assert load_profiles(tmp_path)[1]["lane"].model == "shared-model"
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    path = directory / "profiles.json"
    path.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
        "lane": {"env": {"HOST_ONLY": "1"}}}}), encoding="utf-8")
    path.chmod(0o600)
    profile = load_profiles(tmp_path)[1]["lane"]
    assert profile.model == "shared-model"
    assert profile.environment == ("HOST_ONLY=1",)
    fake = tmp_path / "muse"
    fake.write_text("#!/bin/sh\nprintf 'live-model\\n'\n", encoding="utf-8")
    fake.chmod(0o755)
    probe_muse_model("live-model", binary=str(fake))
    with pytest.raises(AgentDeliveryError, match="not in the live catalogue"):
        probe_muse_model("dead-model", binary=str(fake))


# -C, the grouped top level, and --json on the core reads. The defaults
# don't move in any of it: scripts parse the bare array list prints and
# the object status prints, so --json is the new versioned contract beside
# them rather than a new default.


def _cli_capture(
    capsys: pytest.CaptureFixture[str], arguments: list[str],
) -> tuple[int, str, str]:
    code = cli.main(arguments)
    captured = capsys.readouterr()
    return code, captured.out, captured.err


def _chdir_project(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path]:
    """A project with a nested directory, and an unrelated place to stand in."""
    project = tmp_path / "project"
    (project / ".agentctl").mkdir(parents=True, mode=0o700)
    (project / "nested" / "deep").mkdir(parents=True)
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    monkeypatch.delenv("AGENTCTL_REGISTRY", raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.chdir(elsewhere)
    return project, elsewhere


@pytest.mark.parametrize("spelling", ("-C {dir}", "-C{dir}", "-C={dir}",
                                      "--chdir {dir}", "--chdir={dir}"))
def test_chdir_in_every_spelling_starts_discovery_there(
    spelling: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    nested = project / "nested" / "deep"
    arguments = spelling.format(dir=nested).split(" ")
    code, out, _err = _cli_capture(capsys, [*arguments, "capabilities"])
    assert code == 0
    # A real change of directory, so the upward walk starts in the nested
    # directory and finds the project's registry above it.
    assert json.loads(out)["registry"] == str(project / ".agentctl")
    assert Path.cwd() == nested


def test_repeated_chdir_accumulates_and_relative_paths_follow(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, elsewhere = _chdir_project(tmp_path, monkeypatch)
    code, out, _err = _cli_capture(capsys, [
        "--show-tokens", "-C", str(project), "-C", "nested", "--chdir=deep", "capabilities"])
    assert code == 0
    assert json.loads(out)["registry"] == str(project / ".agentctl")
    assert Path.cwd() == project / "nested" / "deep"

    # The registry a relative --registry names is relative to the new
    # directory too, which is the part a discovery-only -C would get wrong.
    monkeypatch.chdir(elsewhere)
    code, out, _err = _cli_capture(capsys, [
        "-C", str(project), "--registry", "./named", "list", "--json"])
    assert code == 0
    assert json.loads(out) == {
        "schema": "agentctl-list/v1", "registry": str(project / "named"), "agents": []}

    # A value that looks like a command is still the directory.
    monkeypatch.chdir(elsewhere)
    (elsewhere / "chat" / ".agentctl").mkdir(parents=True, mode=0o700)
    code, out, _err = _cli_capture(capsys, ["-C", "chat", "capabilities"])
    assert code == 0
    assert json.loads(out)["registry"] == str(elsewhere / "chat" / ".agentctl")

    # Nothing reads the working directory before the change, so an
    # absolute -C rescues a process whose directory was deleted under it.
    gone = tmp_path / "gone"
    gone.mkdir()
    monkeypatch.chdir(gone)
    gone.rmdir()
    code, out, _err = _cli_capture(capsys, ["-C", str(project), "capabilities"])
    assert code == 0
    assert json.loads(out)["registry"] == str(project / ".agentctl")


@pytest.mark.parametrize("arguments,typed", (
    (["-C", "missing", "quickstart"], "missing"),
    (["-C", "missing", "capabilities"], "missing"),
    (["-C=", "capabilities"], ""),
    (["-C", "project", "-C", "missing", "capabilities"], "missing"),
))
def test_a_chdir_that_cannot_be_entered_is_named_with_exit_2(
    arguments: list[str], typed: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    import errno

    _chdir_project(tmp_path, monkeypatch)
    monkeypatch.chdir(tmp_path)
    code, out, err = _cli_capture(capsys, arguments)
    assert (code, out) == (2, "")
    # The directory as it was typed, not as the earlier -C left it, and the
    # guide doesn't print from somewhere else either.
    assert err == (f"agentctl: cannot change directory to '{typed}': "
                   f"{os.strerror(errno.ENOENT)}\n")


def test_chdir_runs_before_chat_and_before_a_rust_only_refusal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl import chat as chat_module

    project, elsewhere = _chdir_project(tmp_path, monkeypatch)
    seen: list[tuple[list[str], Path, Path]] = []

    def chat_main(argv: object = None, *, prog: str = "agentctl chat",
                  default_state: Path = Path(".agentctl/.chat")) -> int:
        seen.append((list(cast("list[str]", argv)), default_state, Path.cwd()))
        return 7

    monkeypatch.setattr(chat_module, "run_cli", chat_main)
    # --show-tokens used to hide the command from the hand-rolled scan, so
    # this is the shape that would have missed the chat parser entirely.
    code, out, _err = _cli_capture(capsys, [
        "--show-tokens", "-C", str(project / "nested"), "chat", "status"])
    assert (code, out) == (7, "")
    assert seen == [(["status"], project / ".agentctl" / ".chat", project / "nested")]

    monkeypatch.chdir(elsewhere)
    code, out, err = _cli_capture(capsys, ["-C", str(project), "watch", "--once"])
    assert (code, out) == (2, "")
    assert "watch is implemented only by the Rust edition" in err
    # A directory that doesn't exist is named instead, because the change
    # happens before the refusal rather than after it.
    monkeypatch.chdir(elsewhere)
    code, out, err = _cli_capture(capsys, ["-C", "missing", "watch"])
    assert (code, out) == (2, "")
    assert err.startswith("agentctl: cannot change directory to 'missing': ")

    # The stub's help still stands in for the refusal.
    monkeypatch.chdir(elsewhere)
    with pytest.raises(SystemExit) as stopped:
        cli.main(["-C", str(project), "watch", "--help"])
    assert stopped.value.code == 0
    assert "Rust edition only" in capsys.readouterr().out


@pytest.mark.parametrize("arguments", (
    ["list", "-C", "elsewhere"],
    ["list", "--chdir", "elsewhere"],
    ["-C"],
    ["--chdir"],
    ["-C", "--help"],
))
def test_chdir_is_top_level_only_and_a_missing_directory_is_a_usage_error(
    arguments: list[str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _chdir_project(tmp_path, monkeypatch)
    with pytest.raises(SystemExit) as stopped:
        cli.main(arguments)
    assert stopped.value.code == 2
    captured = capsys.readouterr()
    assert (captured.out, bool(captured.err)) == ("", True)


def _visible_commands(root: object) -> tuple[object, list[str]]:
    import argparse

    commands = next(
        action for action in cast("argparse.ArgumentParser", root)._actions
        if isinstance(action, argparse._SubParsersAction))
    return commands, [
        choice.dest for choice in commands._choices_actions
        if choice.help != argparse.SUPPRESS]


def test_the_grouped_top_level_is_the_parser_exactly() -> None:
    # The tables hold names and headings and the parser holds everything
    # else, so they have to agree exactly: the top level lists 39 of the
    # 60 registered commands plus adv, the 21 moved ones sit in the adv
    # table, and no command is in both places or neither. This is what
    # keeps the next command from landing in no tier.
    _commands, visible = _visible_commands(cli.parser())
    grouped = [name for _heading, names in cli._HELP_GROUPS for name in names]
    moved = [name for group in cli._ADV_GROUPS if group.name != "chat"
             for name in group.commands if name not in group.refused]
    assert grouped[-1] == "adv" and "adv" not in visible
    assert sorted(grouped[:-1] + moved) == sorted(visible)
    assert len(grouped) == len(set(grouped)) == 40
    assert len(moved) == len(set(moved)) == 21
    assert len(visible) == 60
    assert not set(grouped) & set(moved)


def test_top_level_help_groups_commands_and_names_only_its_own_options() -> None:
    help_text = cli.parser().format_help()
    headings = [heading for heading, _names in cli._HELP_GROUPS]
    assert headings == [
        "Work with an agent", "Look at what's happening", "Coordinate",
        "Names and harnesses", "Learn more"]
    # Read the listing back the way a person does, so the headings, their
    # order and who's under each one are all pinned by the same assertion.
    rendered: list[tuple[str, list[str]]] = []
    for line in help_text.splitlines():
        if line == "Options:":
            break
        if line.rstrip(":") in headings and line.endswith(":"):
            rendered.append((line.rstrip(":"), []))
        elif rendered and re.match(r"  \S", line):
            rendered[-1][1].append(line.split()[0])
    assert [(heading, tuple(names)) for heading, names in rendered] == list(cli._HELP_GROUPS)

    collapsed = " ".join(help_text.split())
    # Summaries come from the parser, capped at the first sentence, and the
    # rest of a long purpose stays in that command's own help.
    assert "Start a named interactive agent or a resumable headless worker." in collapsed
    assert "Read-only unless --repair-labels" not in collapsed
    assert cli._help_summary("One thing... and another. A second sentence.") == (
        "One thing... and another.")
    assert len(cli._help_summary("word " * 200)) <= cli._HELP_SUMMARY_LIMIT
    assert max(len(line) for line in help_text.splitlines()) <= 100

    options = help_text.split("\nOptions:\n", 1)[1].split("\n\n", 1)[0]
    assert [line.split()[0] for line in options.splitlines() if re.match(r"  \S", line)] == [
        "-C,", "-h,", "--version"]
    # The globals aren't repeated here, but the prose still has to say
    # where they live and how .agentctl is found.
    assert "--show-tokens" not in help_text and "--herdr-bin" not in help_text
    assert ("--registry and the other options every command shares are documented in "
            "each command's help") in collapsed
    assert ("looks for .agentctl in the working directory and each directory above it, "
            "stopping before your home directory") in collapsed
    assert help_text.startswith("usage: agentctl [-h] [-C DIR]... [--version] [COMMAND ...]\n")


def test_bare_agentctl_is_the_help_and_child_help_is_argparses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    import argparse

    _chdir_project(tmp_path, monkeypatch)
    code, bare, err = _cli_capture(capsys, [])
    assert (code, err) == (0, "")
    with pytest.raises(SystemExit) as stopped:
        cli.main(["--help"])
    assert stopped.value.code == 0
    assert capsys.readouterr().out == bare

    # The root class is every child's class too, so the marker is the only
    # thing standing between a child and the grouped rendering.
    root = cli.parser()
    commands, _visible = _visible_commands(root)
    choices = cast("argparse._SubParsersAction[argparse.ArgumentParser]", commands).choices
    children = [choices[name] for name in ("start", "list", "stop", "watch", "chat")]
    for parent in ("alias", "skill"):
        nested, _names = _visible_commands(choices[parent])
        children += list(
            cast("argparse._SubParsersAction[argparse.ArgumentParser]", nested).choices.values())
    for child in children:
        assert child.format_help() == argparse.ArgumentParser.format_help(child)
        assert "--registry" in child.format_help()
    # --json is the one thing that did change in a child's help, and only
    # on the commands that take it.
    for name in sorted(cli._JSON_COMMANDS):
        assert "--json" in choices[name].format_help()
    assert "--json" not in choices["wait"].format_help()


def _json_agent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[Sessions, FakeManagedClient]:
    sessions, fake, _calls = setup(tmp_path, monkeypatch)
    monkeypatch.setenv("AGENTCTL_REGISTRY", str(sessions.registry))
    sessions.start_session("worker", cwd=str(tmp_path))
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    return sessions, fake


def _pretty(text: str) -> object:
    """One JSON document, in the pretty form these commands have always used."""
    document = json.loads(text)
    assert text == json.dumps(document, indent=2, sort_keys=True) + "\n"
    return document


def test_capabilities_and_profiles_gain_a_schema_only_under_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _write_profiles(tmp_path, {
        "local": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "env": {}}})
    registry = str(tmp_path / ".agentctl")
    monkeypatch.setenv("AGENTCTL_REGISTRY", registry)

    code, plain, err = _cli_capture(capsys, ["capabilities"])
    assert (code, err) == (0, "")
    assert _pretty(plain) == {
        "interactive": {"backends": ["herdr"], "harnesses": ["codex", "claude", "muse"]},
        "headless": {"backends": ["herdr", "tmux"], "harnesses": ["codex", "agy", "muse"]},
        "services": ["chat", "mcp"], "registry": registry}
    code, out, err = _cli_capture(capsys, ["capabilities", "--json"])
    assert (code, err) == (0, "")
    assert _pretty(out) == {**json.loads(plain), "schema": "agentctl-capabilities/v1"}

    code, plain, err = _cli_capture(capsys, ["profiles", "--cwd", str(tmp_path)])
    assert (code, err) == (0, "")
    plain_listing = _pretty(plain)
    assert isinstance(plain_listing, dict) and "schema" not in plain_listing
    code, out, err = _cli_capture(capsys, ["profiles", "--cwd", str(tmp_path), "--json"])
    assert (code, err) == (0, "")
    # The listing, not the file it came from, which is agentctl-profiles/v1.
    assert _pretty(out) == {**plain_listing, "schema": "agentctl-profiles-listing/v1"}

    # The versioned documents go through _shown, which the defaults never
    # did: a token-bearing path is masked under --json and left exactly as
    # it was passed without it, because that's the byte stream scripts read.
    token_bearing = str(tmp_path / "archive" / "worker-abc123xy" / ".agentctl")
    code, plain, _err = _cli_capture(
        capsys, ["--registry", token_bearing, "capabilities"])
    assert json.loads(plain)["registry"] == token_bearing
    code, out, _err = _cli_capture(
        capsys, ["--registry", token_bearing, "capabilities", "--json"])
    assert code == 0 and "abc123xy" not in out and "sha256:" in out
    code, out, _err = _cli_capture(
        capsys, ["--show-tokens", "--registry", token_bearing, "capabilities", "--json"])
    assert json.loads(out)["registry"] == token_bearing


def test_list_json_envelopes_todays_rows_and_keeps_the_incomplete_exit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, _fake = _json_agent(tmp_path, monkeypatch)
    broken = sessions.registry / "agents" / "broken"
    broken.mkdir(mode=0o700)
    (broken / "agent.json").write_text("{}", encoding="utf-8")
    (broken / "agent.json").chmod(0o600)

    code, plain, _err = _cli_capture(capsys, ["list"])
    assert code == 1
    rows = _pretty(plain)
    assert isinstance(rows, list)  # still the bare array scripts parse
    code, out, _err = _cli_capture(capsys, ["list", "--json"])
    # An unreadable row exits 1 with its document, never an error envelope.
    assert code == 1
    assert _pretty(out) == {
        "schema": "agentctl-list/v1", "registry": str(sessions.registry), "agents": rows}
    worker = next(row for row in rows if row["name"] == "worker")
    assert worker["capabilities"] and worker["tab_hygiene"]
    assert sessions.get("worker").token not in out

    # A clean listing is the same envelope at exit 0, and --no-probe rows
    # are enveloped the same way.
    (broken / "agent.json").unlink()
    for arguments in (["list", "--json"], ["list", "--no-probe", "--json"]):
        code, out, _err = _cli_capture(capsys, arguments)
        assert code == 0
        document = json.loads(out)
        assert document["schema"] == "agentctl-list/v1"
        assert [row["name"] for row in document["agents"]] == ["worker"]


def test_status_and_its_receipt_carry_their_own_schemas_under_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, _fake = _json_agent(tmp_path, monkeypatch)
    code, plain, _err = _cli_capture(capsys, ["status", "worker"])
    assert code == 0
    plain_status = _pretty(plain)
    assert isinstance(plain_status, dict)
    code, out, _err = _cli_capture(capsys, ["status", "worker", "--json"])
    assert code == 0
    # The row's schema names the record's storage, so the versioned
    # document replaces it rather than sitting beside it. Nothing else
    # moves, and the stored record still has its own.
    assert plain_status["schema"] in (1, "agentctl-session/v3")
    assert _pretty(out) == {**plain_status, "schema": "agentctl-status/v1"}
    assert sessions.get("worker").token not in out

    # An unknown message is a receipt answered by outcome: exit 1, its own
    # document, and the same bytes apart from the schema.
    code, plain, err = _cli_capture(capsys, ["status", "worker", "--message", "missing"])
    assert (code, err) == (1, "")
    plain_receipt = _pretty(plain)
    assert isinstance(plain_receipt, dict) and plain_receipt["state"] == "unknown"
    code, out, err = _cli_capture(
        capsys, ["status", "worker", "--message", "missing", "--json"])
    assert (code, err) == (1, "")
    assert _pretty(out) == {**plain_receipt, "schema": "agentctl-receipt/v1"}

    # Status is the one core read that falls through to the shared write,
    # so the alias a name came through has to survive the schema.
    sessions.rename("worker", "renamed", keep_alias="14d")
    code, out, err = _cli_capture(capsys, ["status", "worker", "--json"])
    assert code == 0 and "worker" in err
    document = _pretty(out)
    assert isinstance(document, dict)
    assert document["schema"] == "agentctl-status/v1"
    assert document["name"] == "renamed"
    assert isinstance(document["alias"], dict)
    assert document["alias"]["old"] == "worker"


def test_the_project_glance_keeps_only_what_each_row_proved() -> None:
    # #3354 agentctl-cli-slice3: the rows list probes, in every shape
    # it can return. A probed interactive row carries queue arrays, a
    # headless row counts, and a cloud, timed-out or unreadable row
    # neither, which has to stay null rather than become a zero
    # nobody proved. The Rust edition asserts the same document and
    # the same human lines for these rows.
    rows: list[dict[str, object]] = [
        {"name": "alice", "agent_status": "idle", "lifecycle": "running",
         "launch": {"harness": "muse", "adapter": "herdr"}, "slot": "lane-a",
         "pending": ["x"], "inflight": [], "failed": []},
        {"name": "head", "agent_status": "working", "lifecycle": "running",
         "harness": "claude", "adapter": "harness-wrapper",
         "queue_state": {"pending": 2, "inflight": 1, "failed": 0}},
        {"name": "cloud", "agent_status": "idle", "lifecycle": "running",
         "harness": "claude", "adapter": "agentcloud"},
        {"name": "slow", "agent_status": "unknown", "lifecycle": "running",
         "harness": "codex", "adapter": "herdr", "probe_timed_out": True,
         "pending": []},
        {"name": "broken", "agent_status": "unknown", "record_error": True},
        {"name": "quiet", "lifecycle": "stopped"},
    ]
    document = cli._project_status(rows, "/r", {"state": "on"})
    assert document["schema"] == "agentctl-project-status/v1"
    assert document["counts"] == {
        "total": 6, "by_agent_status": {"idle": 2, "unknown": 3, "working": 1}}
    agents = cast(list[dict[str, object]], document["agents"])
    # A nested record keeps its harness and adapter under launch.
    assert agents[0] == {
        "name": "alice", "agent_status": "idle", "lifecycle": "running",
        "harness": "muse", "adapter": "herdr", "slot": "lane-a",
        "queue": {"pending": 1, "inflight": 0, "failed": 0},
        "record_error": False}
    assert agents[1]["queue"] == {"pending": 2, "inflight": 1, "failed": 0}
    assert all(agent["queue"] is None for agent in agents[2:])
    assert agents[4]["record_error"] is True and agents[4]["lifecycle"] is None
    # No usable status is unknown, which is what the probe proved.
    assert agents[5]["agent_status"] == "unknown"
    assert cli._project_status_text(document) == (
        "registry: /r\n"
        "agents: 6 (idle 2, unknown 3, working 1)\n"
        "alice idle lifecycle=running harness=muse adapter=herdr slot=lane-a queue=pending:1,inflight:0,failed:0\n"
        "head working lifecycle=running harness=claude adapter=harness-wrapper queue=pending:2,inflight:1,failed:0\n"
        "cloud idle lifecycle=running harness=claude adapter=agentcloud queue=unknown\n"
        "slow unknown lifecycle=running harness=codex adapter=herdr queue=unknown\n"
        "broken unknown queue=unknown record-error\n"
        "quiet unknown lifecycle=stopped queue=unknown\n")
    empty = cli._project_status([], "/r", {})
    assert empty["counts"] == {"total": 0, "by_agent_status": {}}
    assert cli._project_status_text(empty) == "registry: /r\nagents: 0\n"


def test_bare_status_is_the_project_glance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # No caller can be parsing an invocation that used to be a usage
    # error, so bare status answers in short human text and keeps the
    # versioned document for --json. Status NAME is held whole above.
    sessions, _fake = _json_agent(tmp_path, monkeypatch)

    code, out, err = _cli_capture(capsys, ["status", "--json"])
    assert code == 0
    document = _pretty(out)
    assert isinstance(document, dict)
    assert document["schema"] == "agentctl-project-status/v1"
    assert document["registry"] == str(sessions.registry)
    assert document["counts"] == {"total": 1, "by_agent_status": {"idle": 1}}
    assert document["agents"] == [{
        "name": "worker", "agent_status": "idle", "lifecycle": "running",
        "harness": "codex", "adapter": "herdr", "slot": None,
        "queue": {"pending": 0, "inflight": 0, "failed": 0},
        "record_error": False}]
    assert isinstance(document["tab_hygiene"], dict)
    code, human, err = _cli_capture(capsys, ["status"])
    assert code == 0
    assert human == (
        f"registry: {sessions.registry}\nagents: 1 (idle 1)\n"
        "worker idle lifecycle=running harness=codex adapter=herdr "
        "queue=pending:0,inflight:0,failed:0\n")
    # Tab hygiene warns on standard error, once, and only when off.
    hygiene = cast(dict[str, object], document["tab_hygiene"])
    assert err.count("tab hygiene is off") == (1 if hygiene["state"] == "off" else 0)

    # An empty registry is an answer, not a failure.
    code, out, _err = _cli_capture(
        capsys, ["--registry", str(tmp_path / "empty"), "status"])
    assert code == 0
    assert out == f"registry: {tmp_path / 'empty'}\nagents: 0\n"

    # An unreadable record keeps its row and the exit code list gives
    # it, in both modes.
    broken = sessions.registry / "agents" / "broken"
    broken.mkdir(mode=0o700)
    (broken / "agent.json").write_text("{}", encoding="utf-8")
    (broken / "agent.json").chmod(0o600)
    for arguments in (["status"], ["status", "--json"], ["list", "--json"]):
        code, _out, _err = _cli_capture(capsys, arguments)
        assert code == 1, arguments
    code, out, _err = _cli_capture(capsys, ["status", "--json"])
    document = json.loads(out)
    row = next(item for item in document["agents"] if item["name"] == "broken")
    assert row["record_error"] is True and row["queue"] is None
    assert document["counts"]["total"] == 2

    # The flags that name one agent's launch spec or one queued
    # prompt refuse without a name, in words and in JSON.
    for arguments, message in (
        (["status", "--message", "m1"], "status --message requires NAME"),
        (["status", "--show-argv"], "status --show-argv requires NAME"),
    ):
        code, out, err = _cli_capture(capsys, arguments)
        assert (code, out, err) == (2, "", f"agentctl: {message}\n")
        code, out, err = _cli_capture(capsys, [*arguments, "--json"])
        assert code == 2
        assert json.loads(out) == {
            "schema": "agentctl-error/v1", "command": "status",
            "error": message, "exit_code": 2}

    # An empty name isn't a missing one: validation refuses it, as
    # the Rust edition's Some("") does, rather than glancing.
    code, out, err = _cli_capture(capsys, ["status", ""])
    assert code == 75 and out == "" and "agent name must start" in err

    with pytest.raises(SystemExit) as stopped:
        cli.main(["status", "--help"])
    assert stopped.value.code == 0
    # Flattened, as the neighbours have it: the parser chooses the
    # wrap points, and a phrase split across lines is still the help.
    help_text = " ".join(capsys.readouterr().out.split())
    assert "[NAME]" in help_text and "agentctl-project-status/v1" in help_text
    assert "project glance" in help_text


def test_doctor_documents_print_themselves_at_their_own_exit_codes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, _fake = _json_agent(tmp_path, monkeypatch)
    broken = sessions.registry / "agents" / "broken"
    broken.mkdir(mode=0o700)
    (broken / "agent.json").write_text("{}", encoding="utf-8")
    (broken / "agent.json").chmod(0o600)

    code, plain, _err = _cli_capture(capsys, ["doctor"])
    assert code == 1
    plain_report = _pretty(plain)
    assert isinstance(plain_report, dict)
    assert plain_report["clean"] is False and "schema" not in plain_report
    code, out, err = _cli_capture(capsys, ["doctor", "--json"])
    assert (code, err) == (1, "")  # findings, not a failure to report them
    assert _pretty(out) == {**plain_report, "schema": "agentctl-doctor/v1"}

    # The archived-session report is a different document, with a schema
    # of its own, and it exits 0 either way. The unreadable record goes
    # first, because the claims scan refuses rather than guess it owns
    # no session.
    (broken / "agent.json").unlink()
    code, plain, _err = _cli_capture(capsys, ["doctor", "--archived-native-sessions"])
    assert (code, _err) == (0, "")
    plain_archived = _pretty(plain)
    assert isinstance(plain_archived, dict) and "schema" not in plain_archived
    code, out, err = _cli_capture(
        capsys, ["doctor", "--archived-native-sessions", "--json"])
    assert (code, err) == (0, "")
    assert _pretty(out) == {
        **plain_archived, "schema": "agentctl-doctor-archived-native-sessions/v1"}


def test_read_json_carries_the_exact_text_and_the_output_boundary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _sessions, fake = _json_agent(tmp_path, monkeypatch)
    text = "first line\nsecond line without a trailing newline"

    def read(pane_id: str, *, source: str, lines: int) -> str:
        return text

    monkeypatch.setattr(fake, "read", read)
    code, plain, err = _cli_capture(capsys, ["read", "worker"])
    assert (code, plain, err) == (0, text, "")
    code, out, err = _cli_capture(capsys, ["read", "worker", "--json"])
    assert (code, err) == (0, "")
    assert _pretty(out) == {
        "schema": "agentctl-read/v1", "name": "worker", "output": "tail", "text": text}
    code, out, _err = _cli_capture(capsys, ["read", "worker", "--output", "all", "--json"])
    assert code == 0 and json.loads(out)["output"] == "all"


def test_a_runtime_failure_under_json_is_one_document_and_the_usual_message(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, _fake = _json_agent(tmp_path, monkeypatch)
    # A token-shaped name, so the message a failure carries proves the
    # redaction runs on the document and on the line beside it.
    token_shaped = "a" * 32
    for command, arguments, expected in (
        ("status", ["status", token_shaped], 75),
        ("read", ["read", token_shaped], 75),
        ("doctor", ["doctor", "--repair-labels", "--archived-native-sessions"], 2),
    ):
        code, plain, plain_err = _cli_capture(capsys, arguments)
        assert (code, plain) == (expected, "")
        code, out, err = _cli_capture(capsys, [*arguments, "--json"])
        # The exit code keeps its meaning and the message keeps its words;
        # --json only adds the document a script can read.
        assert (code, err) == (expected, plain_err)
        document = _pretty(out)
        assert isinstance(document, dict)
        assert document == {
            "schema": "agentctl-error/v1", "command": command,
            "error": err.removeprefix("agentctl: ").rstrip("\n"),
            "exit_code": expected}
        assert token_shaped not in out + err

    # A registry that isn't a directory is list's own runtime failure,
    # which isn't the same thing as a row it couldn't read.
    not_a_directory = tmp_path / "registry-file"
    not_a_directory.write_text("x", encoding="utf-8")
    code, out, err = _cli_capture(
        capsys, ["--registry", str(not_a_directory), "list", "--json"])
    assert code == 75 and err.startswith("agentctl: unsafe agent registry: ")
    assert json.loads(out) == {
        "schema": "agentctl-error/v1", "command": "list",
        "error": err.removeprefix("agentctl: ").rstrip("\n"), "exit_code": 75}
    assert sessions.registry.is_dir()


def test_a_malformed_profiles_file_and_a_parse_error_stay_distinct_under_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _write_profiles(tmp_path, {
        "local": {"harness": "codex", "mode": "interactive", "argv": ["--yolo"], "env": {}}})
    monkeypatch.setenv("AGENTCTL_REGISTRY", str(tmp_path / ".agentctl"))
    (tmp_path / ".agentctl" / "profiles.json").write_text("{", encoding="utf-8")
    code, out, err = _cli_capture(capsys, ["profiles", "--cwd", str(tmp_path), "--json"])
    document = json.loads(out)
    assert document["schema"] == "agentctl-error/v1"
    assert document["command"] == "profiles" and document["exit_code"] == code != 0
    assert err == f"agentctl: {document['error']}\n"

    # Parse errors stay prose, because --json can just as easily be a
    # prompt or a brief filename somewhere else in the command line.
    for arguments in (["list", "--json", "--bogus"],
                      ["read", "worker", "--json=true"]):
        with pytest.raises(SystemExit) as stopped:
            cli.main(arguments)
        assert stopped.value.code == 2
        captured = capsys.readouterr()
        assert captured.out == "" and "usage: agentctl" in captured.err
        assert "agentctl-error" not in captured.err


@pytest.mark.parametrize("arguments", (
    ["-C", "missing", "--help"],
    ["--help", "-C", "missing"],
    ["-C", "missing", "--version"],
    ["--userguide", "-C", "missing"],
    ["-C", "missing", "list", "--help"],
    ["-C", "missing", "--bogus"],
    ["-C", "missing", "--registry"],
))
def test_chdir_runs_before_help_version_and_parse_errors(
    arguments: list[str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The documented contract in both editions, as `git -C /nope --help`
    # has it: the directory changes before anything else, so a bad one is
    # named instead of a help page, a version, or a parse error about
    # some later word. The cross differential pairs these shapes.
    _chdir_project(tmp_path, monkeypatch)
    code, out, err = _cli_capture(capsys, arguments)
    assert (code, out) == (2, "")
    assert err.startswith("agentctl: cannot change directory to 'missing': ")


def test_a_word_the_prefix_scan_cannot_place_leaves_the_line_to_the_parser(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # The other half of that contract, which the guide now names: an
    # unknown option or a combined short ahead of the -C ends the scan,
    # so the parser answers instead of the directory. Both editions
    # behave this way; "before any parse error" was broader than either.
    _chdir_project(tmp_path, monkeypatch)
    with pytest.raises(SystemExit) as stopped:
        cli.main(["--bogus", "-C", "missing"])
    assert stopped.value.code == 2
    captured = capsys.readouterr()
    assert "unrecognized arguments: --bogus" in captured.err
    assert "cannot change directory" not in captured.err
    with pytest.raises(SystemExit) as stopped:
        cli.main(["-hC", "missing"])
    assert stopped.value.code == 0
    captured = capsys.readouterr()
    assert "Work with an agent:" in captured.out


def test_printed_commands_pin_the_herdr_the_command_probed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    nested = project / "nested"
    # The caller is still standing where they typed `-C`, so a Herdr path
    # with a directory in it names a different program there, or none.
    # The exact commands turn it absolute where the prefix is built; a
    # bare name stays a PATH lookup.
    monkeypatch.chdir(tmp_path)
    code, _out, err = _cli_capture(capsys, [
        "-C", "project/nested", "--herdr-bin", "./bin/herdr", "stop", "ghost"])
    assert code == 75
    assert (f"Recovery command: agentctl --registry={project / '.agentctl'} "
            f"--herdr-bin={nested / 'bin/herdr'} doctor\n") in err
    monkeypatch.chdir(tmp_path)
    _code, _out, err = _cli_capture(capsys, [
        "-C", "project/nested", "--herdr-bin", "custom-herdr", "stop", "ghost"])
    assert "--herdr-bin=custom-herdr doctor\n" in err

    # The other renderer, behind `dead_native_recovery` and the retry and
    # revive commands a refused `--retire-dead-native` prints.
    fake = FakeManagedClient()
    fake.herdr_bin = "./bin/herdr"
    sessions = Sessions(cast(HerdrClient, fake), project / ".agentctl")
    monkeypatch.chdir(nested)
    assert sessions._printed_prefix() == [
        "agentctl", f"--registry={project / '.agentctl'}",
        f"--herdr-bin={nested / 'bin/herdr'}"]
    fake.herdr_bin = "custom-herdr"
    assert sessions._printed_prefix() == [
        "agentctl", f"--registry={project / '.agentctl'}", "--herdr-bin=custom-herdr"]


def test_a_parse_error_recovery_names_the_registry_discovery_chooses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    nested = project / "nested"
    # The same command without `--bogus` discovers the project's
    # registry, so the recovery a parse error prints has to name that
    # one rather than a `.agentctl` under the nested directory that
    # doesn't exist. The environment and an explicit spelling follow the
    # real entry point's precedence too.
    for arguments, registry in (
        (["-C", "project/nested", "--herdr-bin", "./bin/herdr",
          "stop", "lane", "--bogus"], project / ".agentctl"),
        (["-C", "project/nested", "--registry", "./named",
          "stop", "lane", "--bogus"], nested / "named"),
    ):
        monkeypatch.chdir(tmp_path)
        with pytest.raises(SystemExit) as stopped:
            cli.main(arguments)
        assert stopped.value.code == 2
        err = capsys.readouterr().err
        assert f"Recovery command: agentctl --registry={registry} " in err, err
        if "./bin/herdr" in arguments:
            assert f"--herdr-bin={nested / 'bin/herdr'} doctor\n" in err
    monkeypatch.setenv("AGENTCTL_REGISTRY", str(tmp_path / "env-reg"))
    monkeypatch.chdir(tmp_path)
    with pytest.raises(SystemExit):
        cli.main(["-C", "project/nested", "stop", "lane", "--bogus"])
    assert f"--registry={tmp_path / 'env-reg'} " in capsys.readouterr().err

    # The legacy command keeps its own default: it never discovered
    # upward, so its parser must not borrow agentctl's resolution.
    monkeypatch.delenv("AGENTCTL_REGISTRY")
    monkeypatch.chdir(nested)
    with pytest.raises(SystemExit):
        legacy_cli.main(["stop", "--bogus"])
    assert f"--registry={nested / '.herdr-agents'} " in capsys.readouterr().err


def test_read_json_masks_a_token_in_plain_terminal_text(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl.subagents import redact_token_values, token_marker

    _sessions, fake = _json_agent(tmp_path, monkeypatch)
    token = "17938060650000000000000000000002"
    # No archive or revive path here: one of those needles makes the
    # string scrubber scan the whole text anyway, which is how a casual
    # check of this looked fine.
    message_id = "17938060650000000000-123"
    text = (f"token is {token} ok\n--expected-token={token}\n"
            f"message {message_id}\ncommit {'a' * 40}\n")

    def read(pane_id: str, *, source: str, lines: int) -> str:
        return text

    monkeypatch.setattr(fake, "read", read)
    # The default is raw terminal text by design. The versioned document
    # is the form a script saves and shares, and it promises masking, so
    # `--show-tokens` has to mean something here. A commit isn't a token.
    code, plain, _err = _cli_capture(capsys, ["read", "worker"])
    assert (code, plain) == (0, text)
    code, out, _err = _cli_capture(capsys, ["read", "worker", "--json"])
    assert code == 0 and token not in out and token_marker(token) in out
    # The scan's cost, which the help and the guide now say out loud: a
    # message id in pane text has a token's shape and the read document
    # carries no id of its own to protect it, so it masks too. The
    # --json help must not promise the exact text for that reason.
    assert message_id not in out and token_marker(message_id) in out
    assert "a" * 40 in out
    with pytest.raises(SystemExit):
        cli.main(["read", "--help"])
    help_text = " ".join(capsys.readouterr().out.split())
    assert "a message id sitting in pane text" in help_text
    assert "exact text" not in help_text
    code, out, _err = _cli_capture(
        capsys, ["--show-tokens", "read", "worker", "--json"])
    assert code == 0 and token in out
    # Only the read document's text is shape-scanned. An MCP result
    # carries a whole rendered document under `text`, and a message id
    # inside it is not a token, whatever its shape.
    rendered = {"content": [{"type": "text",
                             "text": '{"message_id": "17938060650000000000-123"}'}]}
    assert redact_token_values(rendered) == rendered


def test_a_broken_pipe_under_json_is_not_a_traceback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    import errno

    _chdir_project(tmp_path, monkeypatch)

    class BrokenStdout:
        def write(self, _text: str) -> int:
            raise BrokenPipeError(errno.EPIPE, os.strerror(errno.EPIPE))

        def flush(self) -> None:
            raise BrokenPipeError(errno.EPIPE, os.strerror(errno.EPIPE))

    # Standard output is what broke, so there's no second document to
    # print to it: the plain behaviour stands, in both spellings.
    for arguments in (["capabilities"], ["capabilities", "--json"],
                      ["list", "--json"]):
        monkeypatch.setattr(sys, "stdout", BrokenStdout())
        code = cli.main(arguments)
        captured = capsys.readouterr()
        assert code == 2, arguments
        assert captured.err.endswith(f"agentctl: {os.strerror(errno.EPIPE)}\n"), arguments


# adv, the advanced tier (#3351 agentctl-cli-slice2). One table drives
# the prescan, the listings, the prefixes and the alias notes, and the
# verbs stay registered where they always were, so an old spelling
# reaches exactly the parser it reached before.


def _run_cli(
    capsys: pytest.CaptureFixture[str], arguments: list[str],
) -> tuple[int, str, str]:
    """One main() call however it ends: a return, or argparse's exit."""
    try:
        code = cli.main(arguments)
    except SystemExit as stopped:
        assert isinstance(stopped.code, int)
        code = stopped.code
    captured = capsys.readouterr()
    return code, captured.out, captured.err


def _listed(text: str) -> list[str]:
    return [line.split()[0] for line in text.splitlines() if re.match(r"  \S", line)]


def _chat_listed(text: str) -> list[str]:
    section = text.split("\ncommands:\n", 1)[1].split("\nExamples:", 1)[0]
    return [line.split()[0] for line in section.splitlines()
            if re.match(r"    \S", line)]


def test_the_tier_table_is_the_parsers_exactly() -> None:
    from agentctl import chat as chat_module

    # The table itself, exact: 60 top-level commands, 21 of which
    # move, plus four names refused by name.
    assert [(group.name, group.heading, group.commands, group.refused)
            for group in cli._ADV_GROUPS] == [
        ("delivery", "Delivery evidence",
         ("receipt", "prompts", "answer", "pacing"), ("pacing",)),
        ("session", "Naming internals",
         ("anchor", "promote", "bind-session", "bind-profile"), ()),
        ("ops", "Operations",
         ("watch", "watch-agents", "tabs", "services", "install-units", "redact",
          "kill-pid", "migrate", "migrate-layout", "strict-check",
          "strict-resume", "trampoline"), ("tabs", "services")),
        ("recovery", "Recovery",
         ("restore", "restore-teams", "team", "reset", "repair"), ("team",)),
        ("chat", "Chat administration",
         ("launch", "init", "tick", "run", "deregister"), ()),
    ]
    _commands, registered = _visible_commands(cli.parser())
    top = [name for _heading, names in cli._HELP_GROUPS for name in names]
    routable = [name for group in cli._ADV_GROUPS if group.name != "chat"
                for name in group.commands]
    refused = [name for group in cli._ADV_GROUPS for name in group.refused]
    # Three sets over the top parser: listed, moved and refused by name
    # partition what main() can place, and a verb in two places fails.
    assert len(top + routable) == len(set(top + routable))
    assert sorted((set(top) - {"adv"}) | (set(routable) - set(refused))) == sorted(registered)
    assert sorted(refused) == ["pacing", "services", "tabs", "team"]
    assert not set(refused) & set(registered)
    assert set(refused) <= set(cli._RUST_ONLY)
    # idle is the fifth refused name and it stays at the top, unlisted
    # because it isn't registered, but in no adv group either.
    assert "idle" in cli._RUST_ONLY and "idle" not in routable + top + registered
    # The 25 names this edition doesn't know at all gain nothing here: a
    # tiering slice isn't where a parity decision gets made.
    unknown = {
        "approvals", "approve", "cancel", "codex-goal", "compact", "console",
        "deny", "failed", "handback", "handover", "health", "history", "inbox",
        "interrupt", "queue", "rebind-slot", "recovery", "requests",
        "retire-stale-registration", "run-headless", "shutdown", "start-recovery",
        "tail", "takeover", "turnover",
    }
    assert len(unknown) == 25
    chat_adv = list(cli._ADV_GROUPS[-1].commands)
    assert not unknown & (set(registered) | set(top) | set(routable)
                          | set(chat_adv) | set(cli._RUST_ONLY))

    # The chat split, against the chat parser itself and its descriptions.
    chat_parser = chat_module._cli_parser()
    _chat_commands, chat_registered = _visible_commands(chat_parser)
    hidden = cast("tuple[str, ...]", getattr(chat_parser, "_hidden_commands"))
    assert list(hidden) == chat_adv
    assert sorted(chat_registered) == sorted(chat_module.COMMAND_DESCRIPTIONS)
    kept = [name for name in chat_registered if name not in hidden]
    assert kept == ["status", "history", "context", "reply", "close",
                    "quickstart", "userguide"]
    assert len(kept + chat_adv) == len(set(kept + chat_adv)) == len(chat_registered)
    assert _chat_listed(chat_parser.format_help()) == kept
    # herdr-chat has no adv, so the legacy listing keeps every verb.
    legacy = chat_module._cli_parser(prog="herdr-chat", default_state=Path(".herdr-chat"))
    assert getattr(legacy, "_hidden_commands") == ()
    assert _chat_listed(legacy.format_help()) == chat_registered
    assert "herdr-chat launch" in legacy.format_help()


def test_the_legacy_trio_points_at_agentctl(
    capsys: pytest.CaptureFixture[str],
) -> None:
    # #3354 agentctl-cli-slice3: each compatibility surface says what
    # it still owns and where new work goes, in the words the Rust
    # edition prints where it has the same surface.
    from agentctl import chat as chat_module
    from agentctl.foreign import cli as foreign_cli

    flat = " ".join(legacy_cli._parser().format_help().split())
    for exact in (
        "This is a compatibility surface, not where new work goes.",
        "the queue for a Herdr pane that was never registered as a named agent "
        "(the --pane commands, with --queue), which agentctl can't express",
        "the .herdr-agents registry and .herdr-agent queue defaults",
        "Start and manage named agents with agentctl, whose registry is .agentctl",
    ):
        assert exact in flat, exact

    assert foreign_cli.main(["--help"]) == 0
    flat = " ".join(capsys.readouterr().out.split())
    for exact in (
        "This is a compatibility surface for workers that already run this way, "
        "not where new work goes.",
        "the turn-runner worker registry and runtime state, keeper, migrate and "
        "the internal __runner entry included",
        "Its down is still how a live turn runner stops, when agentctl stop asks for it",
        "Start and manage named agents, headless lanes included, with agentctl.",
    ):
        assert exact in flat, exact

    legacy = chat_module._cli_parser(prog="herdr-chat", default_state=Path(".herdr-chat"))
    flat = " ".join(legacy.format_help().split())
    for exact in (
        "This is the Python-only Google Chat transport",
        "It isn't the Rust edition's agentctl chat",
        "different verbs, so a command from one help won't run in the other.",
        "New chat work goes to agentctl chat.",
    ):
        assert exact in flat, exact
    # This edition's own chat help doesn't claim to be the legacy one.
    assert "Python-only Google Chat transport" not in " ".join(
        chat_module._cli_parser().format_help().split())

    # The replace stub used to promise the same pane and tab, which
    # is the case profile environment rules out.
    with pytest.raises(SystemExit):
        cli.main(["replace", "--help"])
    flat = " ".join(capsys.readouterr().out.split())
    assert "relaunch it in its slot" in flat
    assert "always gets a fresh tab and the old pane closes" in flat
    assert "same pane, tab and slot" not in flat
    assert "no same-pane reuse" not in flat


def test_adv_listings_and_every_help_form(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _chdir_project(tmp_path, monkeypatch)

    code, listing, err = _run_cli(capsys, ["adv"])
    assert (code, err) == (0, "")
    assert listing.startswith(
        "Advanced commands\n\nUsage: agentctl adv <GROUP> <COMMAND> [OPTIONS]\n")
    assert _listed(listing) == [group.name for group in cli._ADV_GROUPS]
    collapsed = " ".join(listing.split())
    for phrase in ("Prefixes work only inside adv", "an exact name always wins",
                   "old spellings remain hidden aliases",
                   "scripts should spell commands in full"):
        assert phrase in collapsed
    for form in (["adv", "-h"], ["adv", "--help"]):
        assert _run_cli(capsys, form) == (0, listing, "")

    summaries = cli._command_summaries(cli.parser())
    for group in cli._ADV_GROUPS:
        code, text, err = _run_cli(capsys, ["adv", group.name])
        assert (code, err) == (0, "")
        assert text.startswith(
            f"agentctl adv {group.name}: {group.heading}\n\n"
            f"Usage: agentctl adv {group.name} <COMMAND> [OPTIONS]\n")
        # Only what this edition registers: promising tabs and then
        # refusing it would overstate the surface.
        assert _listed(text) == [name for name in group.commands
                                 if name not in group.refused]
        for form in (["adv", group.name, "-h"], ["adv", group.name, "--help"]):
            assert _run_cli(capsys, form) == (0, text, "")
        if group.name != "chat":
            for name in _listed(text):
                assert summaries[name] in " ".join(text.split())
    # A bare group prefix lists the group it names.
    assert _run_cli(capsys, ["adv", "r"]) == _run_cli(capsys, ["adv", "recovery"])
    _code, chat_listing, _err = _run_cli(capsys, ["adv", "chat"])
    assert "Launch a coordinator in this Herdr pane" in " ".join(chat_listing.split())

    # A verb's help is the same help however it's spelled, and --registry
    # still appears in it. The usage line may name the alias; it works.
    for adv_form, alias in (
        (["adv", "ops", "watch", "--help"], ["watch", "--help"]),
        (["adv", "ops", "migrate-layout", "--help"], ["migrate-layout", "--help"]),
        (["adv", "chat", "run", "--help"], ["chat", "run", "--help"]),
    ):
        code, text, err = _run_cli(capsys, adv_form)
        assert (code, err) == (0, "")
        assert (code, text, err) == _run_cli(capsys, alias)
    assert "--registry" in _run_cli(capsys, ["adv", "ops", "watch", "--help"])[1]
    run_help = _run_cli(capsys, ["adv", "chat", "run", "--help"])[1]
    assert "--state" in run_help and "Example: agentctl adv chat run" in run_help

    # Chat's own help keeps the reply loop and the guides, teaches the
    # adv form in its examples, and points at the group.
    code, chat_help, err = _run_cli(capsys, ["chat", "--help"])
    assert (code, err) == (0, "")
    assert _chat_listed(chat_help) == ["status", "history", "context", "reply",
                                       "close", "quickstart", "userguide"]
    assert "Chat administration lives under 'agentctl adv chat'" in chat_help
    for verb in ("launch", "init", "run"):
        assert f"agentctl adv chat {verb}" in chat_help
        assert f"agentctl chat {verb}" not in chat_help
    assert _run_cli(capsys, ["chat"]) == (0, chat_help, "")
    quickstart = _run_cli(capsys, ["chat", "quickstart"])[1]
    assert "agentctl adv chat launch" in quickstart
    assert "agentctl chat launch" not in quickstart

    # The top level lists 39 plus adv, under Learn more.
    top_help = cli.parser().format_help()
    learn = top_help.split("\nLearn more:\n", 1)[1].split("\nOptions:", 1)[0]
    assert _listed(learn) == ["quickstart", "userguide", "adv"]
    assert cli._ADV_SUMMARY in " ".join(top_help.split())
    # Python has no help command, and adv doesn't invent one.
    code, out, err = _run_cli(capsys, ["help", "adv"])
    assert (code, out) == (2, "") and "invalid choice: 'help'" in err


def test_prefixes_work_only_inside_adv_and_an_exact_name_wins(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _chdir_project(tmp_path, monkeypatch)

    # watch, migrate and restore all prefix a sibling, so the person who
    # typed the whole word gets that word (grant is the other edition's).
    for arguments, canonical in (
        (["adv", "ops", "watch"], ["watch"]),
        (["adv", "ops", "migrate", "worker", "--backend", "herdr"],
         ["migrate", "worker", "--backend", "herdr"]),
        (["adv", "recovery", "restore"], ["restore"]),
        (["adv", "o", "watch-"], ["watch-agents"]),
        (["adv", "d", "a", "worker", "--option", "2"],
         ["answer", "worker", "--option", "2"]),
        (["adv", "c", "t"], ["chat", "tick"]),
        (["--registry", "reg", "adv", "s", "bind-s", "w", "ID"],
         ["--registry", "reg", "bind-session", "w", "ID"]),
    ):
        assert cli._apply_adv_tier(list(arguments), 2 if arguments[0].startswith("--") else 0) == (
            canonical, 2 if arguments[0].startswith("--") else 0)
    # And through main(), where the exact name meets its own refusal
    # instead of an ambiguity error.
    code, out, err = _run_cli(capsys, ["adv", "ops", "watch"])
    assert (code, out) == (2, "") and "watch is implemented only" in err

    # An ambiguous prefix in each group lists its candidates in table
    # order and exits 2 rather than guessing. Chat's verbs all start
    # with different letters, so only the empty token is ambiguous
    # there; the five groups are the same way.
    for arguments, message in (
        (["adv", "delivery", "p"],
         "agentctl: ambiguous adv prefix 'p' in 'adv delivery': prompts, pacing\n"),
        (["adv", "session", "b"],
         "agentctl: ambiguous adv prefix 'b' in 'adv session': "
         "bind-session, bind-profile\n"),
        (["adv", "ops", "w"],
         "agentctl: ambiguous adv prefix 'w' in 'adv ops': watch, watch-agents\n"),
        (["adv", "rec", "res"],
         "agentctl: ambiguous adv prefix 'res' in 'adv recovery': "
         "restore, restore-teams, reset\n"),
        (["adv", "chat", ""],
         "agentctl: ambiguous adv prefix '' in 'adv chat': "
         "launch, init, tick, run, deregister\n"),
        (["adv", ""],
         "agentctl: ambiguous adv prefix '' in 'adv': "
         "delivery, session, ops, recovery, chat\n"),
        (["adv", "bogus"],
         "agentctl: unknown adv group 'bogus' "
         "(groups: delivery, session, ops, recovery, chat)\n"),
        (["adv", "recovery", "bogus"],
         "agentctl: unknown adv command 'bogus' in 'adv recovery' "
         "(run 'agentctl adv recovery' to list its commands)\n"),
        (["adv", "delivery", "failed"],
         "agentctl: unknown adv command 'failed' in 'adv delivery' "
         "(run 'agentctl adv delivery' to list its commands)\n"),
        (["adv", "ops", "idle"],
         "agentctl: unknown adv command 'idle' in 'adv ops' "
         "(run 'agentctl adv ops' to list its commands)\n"),
        (["adv", "chat", "status"],
         "agentctl: unknown adv command 'status' in 'adv chat' "
         "(run 'agentctl adv chat' to list its commands)\n"),
        # A single dash isn't an option, so it's an unknown name at
        # whichever level it stands, as the other edition has it.
        (["adv", "-"],
         "agentctl: unknown adv group '-' "
         "(groups: delivery, session, ops, recovery, chat)\n"),
        (["adv", "ops", "-"],
         "agentctl: unknown adv command '-' in 'adv ops' "
         "(run 'agentctl adv ops' to list its commands)\n"),
    ):
        assert _run_cli(capsys, arguments) == (2, "", message), arguments

    # Top-level and old-alias spellings never take prefixes.
    for arguments in (["wat"], ["watch-a"], ["mig"], ["chat", "la"], ["ad"]):
        code, out, err = _run_cli(capsys, arguments)
        assert (code, out) == (2, ""), arguments
        assert "invalid choice" in err


@pytest.mark.parametrize("group,verb,prefix", (
    ("delivery", "pacing", "pac"),
    ("ops", "tabs", "ta"),
    ("ops", "services", "se"),
    ("recovery", "team", "t"),
))
def test_a_name_refused_by_name_refuses_identically_under_adv(
    group: str, verb: str, prefix: str,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _chdir_project(tmp_path, monkeypatch)
    # Routable, exact and by prefix, but never listed -- and the refusal
    # is the existing one, word for word, with exit 2 and no stdout.
    old = _run_cli(capsys, [verb])
    assert old[0] == 2 and old[1] == ""
    assert f"agentctl: {verb} is implemented only by the Rust edition" in old[2]
    assert _run_cli(capsys, ["adv", group, verb]) == old
    assert _run_cli(capsys, ["adv", group, prefix]) == old
    assert verb not in _listed(_run_cli(capsys, ["adv", group])[1])
    # A terminal hears the same refusal and no alias note. Saying the
    # old spelling still works, right before refusing it, would be
    # both wrong and a difference from the adv form; pipes alone
    # can't see that, which is how it slipped through once.
    terminal = _pty_stderr([verb])
    assert terminal == (old[0], old[2])
    assert _pty_stderr(["adv", group, verb]) == terminal
    assert capsys.readouterr().out == ""
    # idle stays at the top and keeps the same refusal there.
    code, out, err = _run_cli(capsys, ["idle"])
    assert (code, out) == (2, "") and "idle is implemented only" in err


def test_a_moved_verb_from_each_group_answers_the_same_both_ways(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    registry = str(project / ".agentctl")
    for adv_form, alias in (
        (["adv", "delivery", "receipt", "w", "id"], ["receipt", "w", "id"]),
        (["adv", "delivery", "prompts", "ghost"], ["prompts", "ghost"]),
        (["adv", "session", "anchor", "ghost"], ["anchor", "ghost"]),
        (["adv", "ops", "migrate-layout"], ["migrate-layout"]),
        (["adv", "recovery", "reset", "ghost"], ["reset", "ghost"]),
        (["adv", "recovery", "restore"], ["restore"]),
        (["adv", "chat", "deregister", "--bridge", "x"],
         ["chat", "deregister", "--bridge", "x"]),
    ):
        assert _run_cli(capsys, ["--registry", registry, *adv_form]) == _run_cli(
            capsys, ["--registry", registry, *alias]), adv_form

    # No moved verb in this edition takes --json (the core reads all
    # stayed at the top), so migrate-layout is the nearest case: an
    # alias invocation's stdout still parses as exactly one document,
    # with nothing on stderr.
    assert not cli._JSON_COMMANDS & {
        name for group in cli._ADV_GROUPS for name in group.commands}
    code, out, err = _run_cli(capsys, ["--registry", registry, "migrate-layout"])
    assert (code, err) == (0, "")
    assert cast("dict[str, object]", _pretty(out))["registry"] == registry


def _pty_stderr(arguments: list[str]) -> tuple[int, str]:
    """One main() call with stderr on a real terminal, stdout left alone."""
    import pty

    master, slave = pty.openpty()
    stream = os.fdopen(slave, "w")
    previous = sys.stderr
    sys.stderr = stream
    try:
        try:
            code = cli.main(arguments)
        except SystemExit as stopped:
            assert isinstance(stopped.code, int)
            code = stopped.code
    finally:
        sys.stderr = previous
        stream.close()
    chunks = []
    try:
        while chunk := os.read(master, 65536):
            chunks.append(chunk)
    except OSError:
        pass  # the slave closed; a pty master can report that as EIO
    os.close(master)
    return code, b"".join(chunks).decode().replace("\r\n", "\n")


def test_the_alias_note_reaches_a_terminal_and_never_a_pipe(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    registry = str(project / ".agentctl")

    # A pipe hears nothing extra, on either stream.
    code, out, err = _run_cli(capsys, ["watch"])
    assert (code, out) == (2, "") and "note:" not in err
    code, out, err = _run_cli(capsys, ["chat", "deregister", "--bridge", "x"])
    assert (code, out) == (2, "") and "note:" not in err

    # A terminal gets one line on stderr, and the command still does
    # exactly what it did. Globals before the command, and the chat
    # parser's own --state between chat and its verb, don't hide it.
    for arguments, note in (
        (["--registry", registry, "migrate-layout"],
         "agentctl: note: 'agentctl migrate-layout' is now "
         "'agentctl adv ops migrate-layout'; the old spelling still works\n"),
        (["--registry", registry, "--show-tokens", "migrate-layout"],
         "agentctl: note: 'agentctl migrate-layout' is now "
         "'agentctl adv ops migrate-layout'; the old spelling still works\n"),
        (["chat", "launch", "--help"],
         "agentctl: note: 'agentctl chat launch' is now "
         "'agentctl adv chat launch'; the old spelling still works\n"),
        (["chat", "--state", str(tmp_path / "bridge"), "launch", "--help"],
         "agentctl: note: 'agentctl chat launch' is now "
         "'agentctl adv chat launch'; the old spelling still works\n"),
        (["chat", f"--state={tmp_path / 'bridge'}", "launch", "--help"],
         "agentctl: note: 'agentctl chat launch' is now "
         "'agentctl adv chat launch'; the old spelling still works\n"),
    ):
        code, err = _pty_stderr(arguments)
        assert code == 0, arguments
        assert err == note, arguments
        assert capsys.readouterr().out != ""

    # A registered Rust-only verb refuses on a terminal exactly as it
    # does under adv, every one of them: saying the old spelling still
    # works right before the refusal would be wrong in the same way it
    # was for a name this edition doesn't register. Its help page does
    # answer, so that form keeps the note.
    for group in cli._ADV_GROUPS:
        for verb in group.commands:
            if group.name == "chat" or verb in group.refused or verb not in cli._RUST_ONLY:
                continue
            terminal = _pty_stderr([verb])
            assert terminal[0] == 2 and "note:" not in terminal[1], verb
            assert _pty_stderr(["adv", group.name, verb]) == terminal, verb
            assert capsys.readouterr().out == ""
    for arguments, canonical in (
        (["--registry", registry, "--show-tokens", "restore"],
         ["--registry", registry, "--show-tokens", "adv", "recovery", "restore"]),
        (["chat", "deregister", "--bridge", "x"], ["adv", "chat", "deregister"]),
        (["chat", "--state", str(tmp_path / "bridge"), "deregister"],
         ["adv", "chat", "deregister"]),
        (["chat", f"--state={tmp_path / 'bridge'}", "deregister"],
         ["adv", "chat", "deregister"]),
    ):
        terminal = _pty_stderr(arguments)
        assert terminal[0] == 2 and "note:" not in terminal[1], arguments
        assert _pty_stderr(canonical) == terminal, arguments
        assert capsys.readouterr().out == ""
    for arguments, note in (
        (["watch", "--help"], "'agentctl watch' is now 'agentctl adv ops watch'"),
        (["chat", "deregister", "--help"],
         "'agentctl chat deregister' is now 'agentctl adv chat deregister'"),
    ):
        code, err = _pty_stderr(arguments)
        assert code == 0 and note in err, arguments
        assert capsys.readouterr().out != ""

    # The canonical spelling, a verb that stayed put, and a line the scan
    # can't place all stay quiet even on a terminal.
    for arguments in (
        ["adv", "ops", "watch"],
        ["adv", "chat", "deregister"],
        ["idle"],
        ["--bogus", "watch"],
        ["chat", "--bogus", "launch"],
        ["chat", "--help"],
        ["--help", "watch"],
        ["--", "watch", "--help"],
    ):
        _code, err = _pty_stderr(arguments)
        assert "note:" not in err, arguments
        capsys.readouterr()


def test_globals_stand_before_adv_or_after_the_full_verb(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, elsewhere = _chdir_project(tmp_path, monkeypatch)
    registry = str(project / ".agentctl")

    before = _run_cli(capsys, ["--registry", registry, "adv", "ops", "migrate-layout"])
    after = _run_cli(capsys, ["adv", "ops", "migrate-layout", "--registry", registry])
    assert before == after and before[0] == 0
    assert json.loads(before[1])["registry"] == registry
    assert _run_cli(capsys, [
        "--show-tokens", "adv", "ops", "migrate-layout", "--registry", registry,
        "--herdr-bin", "custom-herdr"]) == before
    # -C stands only before the command, which now means before adv.
    monkeypatch.chdir(elsewhere)
    code, out, _err = _run_cli(capsys, ["-C", str(project), "adv", "ops", "migrate-layout"])
    assert code == 0 and json.loads(out)["registry"] == registry
    monkeypatch.chdir(elsewhere)

    # The middle is a usage error naming the level reached, rather than
    # a run from the wrong registry.
    for arguments, message in (
        (["adv", "--registry", registry, "ops", "watch"],
         "agentctl: unexpected '--registry' inside 'adv'; global options go "
         "before 'adv' or after the full command\n"),
        (["adv", "ops", "--registry", registry, "watch"],
         "agentctl: unexpected '--registry' inside 'adv ops'; global options go "
         "before 'adv' or after the full command\n"),
        (["adv", f"--registry={registry}", "ops"],
         f"agentctl: unexpected '--registry={registry}' inside 'adv'; global "
         "options go before 'adv' or after the full command\n"),
        (["adv", "-C", str(project), "ops"],
         "agentctl: unexpected '-C' inside 'adv'; global options go "
         "before 'adv' or after the full command\n"),
        (["adv", "ops", "--version"],
         "agentctl: unexpected '--version' inside 'adv ops'; global options go "
         "before 'adv' or after the full command\n"),
        (["adv", "--show-tokens", "ops"],
         "agentctl: unexpected '--show-tokens' inside 'adv'; global options go "
         "before 'adv' or after the full command\n"),
    ):
        assert _run_cli(capsys, arguments) == (2, "", message), arguments


def test_adv_in_a_tail_a_value_or_a_directory_never_transforms(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    project, elsewhere = _chdir_project(tmp_path, monkeypatch)

    # Text after -- is text, however it's spelled.
    code, out, err = _run_cli(capsys, [
        "--registry", str(project / ".agentctl"), "send", "ghost", "--", "adv"])
    assert (code, out) == (75, "") and "unknown agent 'ghost'" in err
    # A value that spells adv is still the value, in both spellings.
    for arguments in (["--registry=adv", "capabilities"],
                      ["--registry", "adv", "capabilities"]):
        code, out, _err = _run_cli(capsys, arguments)
        assert code == 0 and json.loads(out)["registry"] == "adv"
    # -C adv names a directory.
    (elsewhere / "adv" / ".agentctl").mkdir(parents=True, mode=0o700)
    code, out, _err = _run_cli(capsys, ["-C", "adv", "capabilities"])
    assert code == 0
    assert json.loads(out)["registry"] == str(elsewhere / "adv" / ".agentctl")
    monkeypatch.chdir(elsewhere)

    # Help, --version and --userguide before the command word leave the
    # parser in charge, exactly as the -C scan already had it.
    code, top, _err = _run_cli(capsys, ["--help", "adv", "ops", "watch"])
    assert code == 0 and top == cli.parser().format_help()
    code, out, _err = _run_cli(capsys, ["--version", "adv"])
    assert code == 0 and out.startswith("agentctl ")
    # --userguide isn't an argparse action, so the parser goes on to
    # judge the word after it and adv is its invalid choice. The point
    # is only that the prescan didn't claim the line first.
    code, out, err = _run_cli(capsys, ["--userguide", "adv"])
    assert (code, out) == (2, "") and "invalid choice: 'adv'" in err
    # A -- in command position ends the scan, so the parser answers for
    # what follows: a registered command still runs, and adv, which the
    # parser doesn't register, is its invalid choice.
    code, out, _err = _run_cli(capsys, ["--", "list", "--json",
                                       "--registry", str(project / ".agentctl")])
    assert code == 0 and json.loads(out)["schema"] == "agentctl-list/v1"
    code, out, err = _run_cli(capsys, ["--", "adv", "ops", "watch"])
    assert (code, out) == (2, "") and "invalid choice: 'adv'" in err


def test_a_separator_in_command_position_ends_the_globals(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    """The Python floor drop can't turn an option into a global again."""
    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    registry = str(project / ".agentctl")

    code, out, _err = _run_cli(capsys, ["--", "list", "--json", "--registry", registry])
    assert code == 0 and json.loads(out)["schema"] == "agentctl-list/v1"
    code, out, _err = _run_cli(capsys, ["--registry", registry, "--", "list", "--json"])
    assert code == 0 and json.loads(out)["schema"] == "agentctl-list/v1"
    # --json isn't a global here. It's where the command belongs, and
    # every supported interpreter refuses it there.
    code, out, err = _run_cli(capsys, ["--", "--json", "list"])
    assert (code, out) == (2, "") and err

def test_adv_chat_keeps_bridge_state_and_the_herdr_bin_refusal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl import chat as chat_module

    project, _elsewhere = _chdir_project(tmp_path, monkeypatch)
    seen: list[tuple[list[str], Path]] = []

    def chat_main(argv: object = None, *, prog: str = "agentctl chat",
                  default_state: Path = Path(".agentctl/.chat")) -> int:
        seen.append((list(cast("list[str]", argv)), default_state))
        return 7

    monkeypatch.setattr(chat_module, "run_cli", chat_main)
    # --state collides: the registry alias before adv, bridge state in
    # the tail. The tail is untouched, so the bridge keeps its own.
    bridge = tmp_path / "bridge"
    code, out, err = _run_cli(capsys, [
        "--registry", str(project / ".agentctl"), "adv", "chat", "run",
        "--state", str(bridge), "--interval", "10"])
    assert (code, out, err) == (7, "", "")
    assert seen == [(["run", "--state", str(bridge), "--interval", "10"],
                     project / ".agentctl" / ".chat")]
    # A prefixed spelling canonicalises to the same line, and -C still
    # runs first.
    seen.clear()
    code, _out, _err = _run_cli(capsys, ["-C", str(project), "adv", "c", "t"])
    assert code == 7
    assert seen == [(["tick"], project / ".agentctl" / ".chat")]

    # --herdr-bin before adv chat meets the same refusal chat always had.
    monkeypatch.chdir(_elsewhere)
    for arguments in (["--herdr-bin", "custom-herdr", "adv", "chat", "run"],
                      ["--herdr-bin", "custom-herdr", "chat", "run"]):
        code, out, err = _run_cli(capsys, arguments)
        assert (code, out) == (2, ""), arguments
        assert "--herdr-bin applies to session commands" in err


def test_harness_verbs_name_their_harness_or_mode_first(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _chdir_project(tmp_path, monkeypatch)
    summaries = cli._command_summaries(cli.parser())
    # codex-goal and compact aren't registered in this edition at all,
    # so these three are the whole harness-specific surface here.
    _commands, registered = _visible_commands(cli.parser())
    assert "codex-goal" not in registered and "compact" not in registered
    assert summaries["goal"] == (
        "Inspect or set an interactive agent's goal (native /goal and native "
        "state for Codex; a plain goal instruction for other harnesses).")
    assert "headless or interactive" in summaries["set-effort"]
    assert "validated against its harness" in summaries["set-effort"]
    assert "interactive Muse pane only" in summaries["set-model"]
    # Nothing half-works: goal's other-harness form is a plain instruction
    # by design, and the other two are stubs that refuse every agent.
    for arguments in (["set-effort", "ghost", "high"], ["set-model", "ghost", "m"]):
        code, out, err = _run_cli(capsys, arguments)
        assert (code, out) == (2, ""), arguments
        assert "implemented only by the Rust edition" in err


def _strict_project(tmp_path: Path, config: str = "strict_disk: true\n") -> tuple[Path, Path]:
    project = tmp_path / "project"
    registry = project / ".agentctl"
    registry.mkdir(parents=True)
    (project / ".wrkslots.yml").write_text(config, encoding="utf-8")
    return project, registry


def test_the_strict_declaration_is_parsed_not_scanned(tmp_path: Path) -> None:
    from agentctl import strict_disk

    project, registry = _strict_project(tmp_path)
    # The identical table the Rust edition pins, because a spelling
    # one edition refuses can't launch unboxed in the other. The old
    # regular expression read the first four of these as strict and
    # missed the escaped key entirely.
    for config, expected in (
        ("schema: 2\n", strict_disk.Declaration.ABSENT),
        ("# strict_disk: true\nschema: 2\n", strict_disk.Declaration.ABSENT),
        ('notes: "strict_disk: true"\n', strict_disk.Declaration.ABSENT),
        ("nested:\n  strict_disk: true\n", strict_disk.Declaration.ABSENT),
        ("", strict_disk.Declaration.ABSENT),
        ("strict_disk: false # true\n", strict_disk.Declaration.OFF),
        ("strict_disk: FALSE\n", strict_disk.Declaration.OFF),
        ("strict_disk: true\n", strict_disk.Declaration.ON),
        ("strict_disk: True # on purpose\n", strict_disk.Declaration.ON),
        ("'strict_disk': TRUE\n", strict_disk.Declaration.ON),
        ('"strict\\u005fdisk": true\n', strict_disk.Declaration.ON),
        ('{"strict_disk": true}\n', strict_disk.Declaration.ON),
    ):
        (project / ".wrkslots.yml").write_text(config, encoding="utf-8")
        assert strict_disk.declaration(registry, project) == (project, expected), config
    for config in (
        "strict_disk: yes\n",
        'strict_disk: "true"\n',
        "strict_disk: null\n",
        "strict_disk: 1\n",
        "strict_disk: true\nstrict_disk: false\n",
        "- strict_disk\n",
        "strict_disk: [true\n",
    ):
        (project / ".wrkslots.yml").write_text(config, encoding="utf-8")
        with pytest.raises(AgentDeliveryError):
            strict_disk.declaration(registry, project)
    # Bytes that aren't UTF-8 refuse by name, as the Rust edition's
    # read does, rather than escaping as a bare decode traceback.
    (project / ".wrkslots.yml").write_bytes(b"strict_disk: true\n\xff\xfe\n")
    with pytest.raises(AgentDeliveryError, match="isn't valid UTF-8") as caught:
        strict_disk.declaration(registry, project)
    assert str(project / ".wrkslots.yml") in str(caught.value)


def test_a_slot_copy_cant_defeat_the_python_strict_guard(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    project, registry = _strict_project(tmp_path)
    slot = project / "worktrees" / "slots" / "s1"
    slot.mkdir(parents=True)
    sessions, _fake, calls = setup(tmp_path, monkeypatch)
    sessions.registry = registry
    for copy in ("schema: 2\n", "strict_disk: false\n"):
        (slot / ".wrkslots.yml").write_text(copy, encoding="utf-8")
        with pytest.raises(AgentDeliveryError, match="declares strict_disk"):
            sessions.start_session(
                "lane", cwd=str(slot), mode="headless", harness="codex")
        with pytest.raises(AgentDeliveryError, match="declares strict_disk"):
            sessions.start("lane", cwd=str(slot))
    assert calls == [], "a worker ran in a strict workspace"
    assert not (registry / "agents" / "lane").exists()
    # The converse: a copy can't invent strict mode either.
    from agentctl import strict_disk

    (project / ".wrkslots.yml").write_text("strict_disk: false\n", encoding="utf-8")
    (slot / ".wrkslots.yml").write_text("strict_disk: true\n", encoding="utf-8")
    assert strict_disk.declaration(registry, slot) == (
        project, strict_disk.Declaration.OFF)


def test_every_python_creation_path_refuses_a_strict_workspace(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    project, registry = _strict_project(tmp_path)
    sessions, _fake, calls = setup(tmp_path, monkeypatch)
    sessions.registry = registry
    record = registry / "agents" / "lane"
    record.mkdir(parents=True)
    (record / "agent.json").write_text(
        json.dumps({"name": "lane", "cwd": str(project)}), encoding="utf-8")
    paths: list[Callable[[], object]] = [
        lambda: sessions.start("new", cwd=str(project)),
        lambda: sessions.start_session(
            "new", cwd=str(project), mode="headless", harness="agy"),
        lambda: sessions.adopt(
            "new", pane_id="w1:p1", expected_workspace="project",
            expected_cwd=str(project), harness="codex"),
        lambda: sessions.revive("lane"),
        lambda: sessions.revive_all(),
        lambda: sessions.restart("lane"),
        lambda: sessions.restart_team("lead"),
        lambda: sessions.runtime_operation("lane", "repair"),
        lambda: sessions.runtime_operation("lane", "migrate", backend="tmux"),
    ]
    for path in paths:
        with pytest.raises(AgentDeliveryError, match="declares strict_disk"):
            path()
    assert calls == []
    # The designated coordinator keeps its one named exception, and a
    # dry-run revive still plans: neither creates a lane here, so the
    # guard lets both through to whatever they meet next.
    from agentctl import strict_disk

    (registry / "coordinator.json").write_text('{"name": "top"}', encoding="utf-8")
    strict_disk.refuse_strict(registry, project, "top", action="start the agent")
    with pytest.raises(AgentDeliveryError, match="declares strict_disk"):
        strict_disk.refuse_strict(registry, project, None, action="revive the agents")
    # The dry runs the comment above promises, exercised rather than
    # asserted: planning creates nothing, so both reach the ordinary
    # record load for this malformed lane instead of the strict guard.
    registry.chmod(0o700)
    with pytest.raises(Exception) as dry:
        sessions.revive("lane", dry_run=True)
    assert "strict_disk" not in str(dry.value)
    planned = sessions.revive_all(dry_run=True)
    assert planned["dry_run"] is True and planned["revived"] == 0
    assert planned["blocked"] == 1 and '"action": "blocked"' in json.dumps(planned)
    assert "strict_disk" not in json.dumps(planned)
    # A reset only clears a standing lane's conversation, so it isn't
    # refused as a creation; it meets the ordinary record load instead.
    with pytest.raises(Exception) as caught:
        sessions.runtime_operation("lane", "reset")
    assert "strict_disk" not in str(caught.value)


def test_strict_commands_are_registered_and_refused_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    _chdir_project(tmp_path, monkeypatch)
    for verb in ("strict-check", "strict-resume", "trampoline"):
        old = _run_cli(capsys, [verb])
        assert old[0] == 2 and old[1] == ""
        assert f"agentctl: {verb} is implemented only by the Rust edition" in old[2]
        assert _run_cli(capsys, ["adv", "ops", verb]) == old
        # Registered, so its help answers and the listing promises it.
        code, text, err = _run_cli(capsys, ["adv", "ops", verb, "--help"])
        assert (code, err) == (0, "") and "Rust edition only" in text
        assert verb in _listed(_run_cli(capsys, ["adv", "ops"])[1])


def test_scope_names_match_the_rust_edition_exactly() -> None:
    from agentctl.subagents import _agent_scope_unit

    # The differentials erase the scope name from both sides, so they
    # can't prove the editions name the same scope. These vectors
    # can: rs/agentctl/src/agent_scope.rs pins the identical table.
    for registry, agent, token, expected in (
        ("/work/project/.agentctl", "lane-1", "abc123",
         "agentctl-agent-f95ea9d1047bba62-lane-1-abc123.scope"),
        ("/wörk/pro ject/.agentctl", "la/ne_2", "t-1.2.3.4.5.6.7.8.9.0",
         "agentctl-agent-c386b009f4094a6e-la-ne-2-t1234567890.scope"),
        ("/a", "lane", "t1", "agentctl-agent-7d66707b49cd92d-lane-t1.scope"),
        ("relative/.agentctl", "a", "", "agentctl-agent-8baf630805e471f6-a-.scope"),
    ):
        assert _agent_scope_unit(Path(registry), agent, token) == expected


def test_the_scope_manager_call_is_bounded(monkeypatch: pytest.MonkeyPatch) -> None:
    from agentctl import subagents

    seen: dict[str, object] = {}

    def run(argv: list[str], **options: object) -> CompletedProcess[str]:
        seen.update(options)
        return CompletedProcess(argv, 1, "", "manager said no")

    monkeypatch.setattr(subprocess, "run", run)
    client = type("Client", (), {
        "process_info": lambda _self, _pane: type("Info", (), {"shell_pid": 424242})(),
    })()
    with pytest.raises(RuntimeError, match="manager said no"):
        subagents._enter_agent_scope(client, "w1:p1", "agentctl-agent-x.scope")
    assert seen["timeout"] == 60
