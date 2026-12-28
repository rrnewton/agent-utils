"""Launch specs: written at start, read from the pinned process at adopt and anchor, replayed by revive."""
from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path
from typing import Literal, cast

import pytest

from agentctl import launch_spec, profiles
from agentctl.client import AgentPaneInfo, CustomProcessIdentity, HerdrClient
from agentctl.errors import AgentDeliveryError, HerdrUnavailable
from agentctl.sessions import Sessions
from agentctl.subagents import AgentRecord, _native_session, wrkslots_executable
from .test_herdr_subagents import FakeManagedClient, _nested_v2_record, setup

CODEX = "/usr/local/bin/codex_cli/codex"
CLAUDE = "/usr/local/bin/claude_code/claude"


def foreign(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, harness: str = "codex",
    reported: str | None = None, command_line: tuple[str, ...] | None = None,
) -> tuple[Sessions, FakeManagedClient, str]:
    """One hand-started harness in a one-pane tab, with its pinned process's command line."""
    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    fake = FakeManagedClient()
    fake.workspace = "w1"
    fake.create_tab(workspace_id="w1", label="foreign", cwd=str(tmp_path))
    pane = fake.presentations[-1].pane_id
    fake.infos[pane] = AgentPaneInfo(
        pane, "w1", str(tmp_path), harness, "idle",
        harness if reported else None, reported, terminal_id="term-1", tab_id=fake.presentations[-1].tab_id,
    )
    fake.harness_pids[pane] = 500
    if command_line is not None:
        fake.command_lines[500] = command_line
    return Sessions(cast(HerdrClient, fake), tmp_path / "registry"), fake, pane


def adopt(sessions: Sessions, pane: str, cwd: Path, harness: str = "codex") -> dict[str, object]:
    return sessions.adopt("lead", pane_id=pane, expected_workspace="subagents",
                          expected_cwd=str(cwd), harness=harness)


def kill(fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch, record: AgentRecord) -> None:
    """The harness exits and its pane returns to an idle shell, as after a reboot."""
    process = record.harness_anchor
    assert process is not None and record.pane_id is not None

    def liveness(expected: CustomProcessIdentity) -> Literal["alive", "dead", "unknown"]:
        return "dead" if expected == process else "alive"

    def agent_pane(name: str) -> str:
        matches = [entry[2] for entry in fake.launched if entry[0] == name]
        if not matches:
            raise HerdrUnavailable('agent get: {"error":{"code":"agent_not_found"}}')
        return matches[-1]

    monkeypatch.setattr(fake, "process_liveness", liveness, raising=False)
    monkeypatch.setattr(fake, "agent_pane", agent_pane)
    fake.infos[record.pane_id] = replace(fake.infos[record.pane_id], agent=None, status="unknown",
                                         session_agent=None, session_value=None)


def test_start_records_the_exact_launch_before_herdr_reports_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError):
        manager.start("worker", cwd=str(tmp_path), harness="claude", model="chosen",
                      harness_args=("--dangerously-skip-permissions",))
    record = manager.get("worker")
    spec = record.launch_spec
    assert record.lifecycle == "launch_failed" and spec is not None
    assert spec["source"] == "start" and spec["executable"] is None
    assert spec["argv"] == record.arguments == [
        "--session-id", cast(dict[str, str], record.native_session)["value"],
        "--model", "chosen", "--dangerously-skip-permissions",
    ]
    assert spec["native_session"] == {
        "agent": "claude", "value": cast(dict[str, str], record.native_session)["value"], "source": "asserted",
    }
    assert (spec["cwd"], spec["profile"], spec["workspace_label"]) == (str(tmp_path), None, None)


def test_status_never_prints_a_token_like_launch_value(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1937: a token in argv reaches status only as a flag name, never a value."""
    manager, _fake = setup(tmp_path, monkeypatch)
    token = "sk-test-token-1937"
    manager.start("worker", cwd=str(tmp_path), harness="claude", model="chosen",
                  harness_args=("--api-key", token, f"--effort={token}", token))
    shown = json.dumps(manager.status("worker"))
    listed = json.dumps(manager.list())
    assert token not in shown and token not in listed
    spec = cast(dict[str, object], manager.status("worker")["launch_spec"])
    assert spec["argv"] == ["--session-id", "<set>", "--model", "<set>",
                            "--api-key", "<set>", "--effort=<set>", "<set>"]
    full = cast(dict[str, object], manager.status("worker", show_argv=True)["launch_spec"])
    assert token in json.dumps(full)
    # The persisted record still holds the exact vector for revive replay.
    assert token in json.dumps(manager.get("worker").launch_spec)


@pytest.mark.parametrize("reported", [None, "herdr-conversation"])
def test_adopt_reads_the_pinned_command_line_and_its_conversation(
    reported: str | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, pane = foreign(tmp_path, monkeypatch, reported=reported, command_line=(
        CODEX, "resume", "argv-conversation", "--no-alt-screen", "--dangerously-bypass-approvals-and-sandbox",
    ))
    result = adopt(sessions, pane, tmp_path)
    spec = cast(dict[str, object], result["launch_spec"])
    assert spec["source"] == "adopt" and spec["executable"] == CODEX
    # Human-facing output redacts values (#1937); the record keeps the vector.
    assert spec["argv"] == ["<set>", "<set>", "--no-alt-screen",
                            "--dangerously-bypass-approvals-and-sandbox"]
    recorded = sessions.get("lead").launch_spec
    assert recorded is not None
    assert recorded["argv"] == [
        "resume", "argv-conversation", "--no-alt-screen",
        "--dangerously-bypass-approvals-and-sandbox"]
    assert spec["workspace_label"] == "subagents" and spec["environment_names"] == []
    assert spec["native_session"] == (
        {"agent": "codex", "value": "argv-conversation", "source": "argv"} if reported is None
        else {"agent": "codex", "value": reported, "source": "observed"}
    )
    assert "revive" in cast(list[str], result["capabilities"])


def test_adopt_without_a_readable_command_line_records_no_spec_and_cannot_revive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, pane = foreign(tmp_path, monkeypatch, harness="claude")
    result = adopt(sessions, pane, tmp_path, harness="claude")
    assert "launch_spec" not in result and "revive" not in cast(list[str], result["capabilities"])
    record = sessions.get("lead")
    kill(fake, monkeypatch, record)
    plan = sessions.revive("lead", dry_run=True)
    assert plan["action"] == "blocked"
    assert "agentctl anchor lead --replace" in cast(str, plan["reason"])
    with pytest.raises(AgentDeliveryError, match="no launch spec"):
        sessions.revive("lead")
    assert fake.launched == []


def test_anchor_records_a_caller_conversation_and_refuses_a_contradiction(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, pane = foreign(tmp_path, monkeypatch, harness="claude")
    adopt(sessions, pane, tmp_path, harness="claude")
    fake.command_lines[500] = (CLAUDE, "--dangerously-skip-permissions", "--resume", "launched-as")
    result = sessions.anchor("lead", session="after-clear")
    assert result["launch_spec_source"] == "anchor"
    spec = sessions.get("lead").launch_spec
    assert spec is not None and spec["native_session"] == {
        "agent": "claude", "value": "after-clear", "source": "caller",
    }
    # The caller-named conversation is the record's own too, not the
    # spec's alone (#1603 agentctl-orphaned-harness).
    native = sessions.get("lead").native_session
    assert native is not None and native["value"] == "after-clear"
    other_root = tmp_path / "other"
    other_root.mkdir()
    other, _other_fake, other_pane = foreign(other_root, monkeypatch, harness="claude", reported="reported",
                                             command_line=(CLAUDE, "--resume", "reported"))
    adopt(other, other_pane, other_root, harness="claude")
    before = other.get("lead").launch_spec
    with pytest.raises(AgentDeliveryError, match="contradicts the session Herdr reports"):
        other.anchor("lead", session="different")
    assert other.get("lead").launch_spec == before


def test_anchor_refuses_a_caller_session_contradicting_a_bound_goal_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: plain anchor names a conversation
    # the record does not yet know. It must not write that id into the
    # spec alone over a bound goal session, bypassing the queue and
    # pending-prompt safeguards of a new-conversation rebind.
    sessions, fake, pane = foreign(tmp_path, monkeypatch, harness="claude")
    adopt(sessions, pane, tmp_path, harness="claude")
    sessions.bind_session("lead", "sess-old")
    record = sessions.get("lead")
    record.native_session = None  # the legacy asserted form: goal alone
    sessions._save(record)
    before = sessions.get("lead").to_document()
    fake.command_lines[500] = (CLAUDE, "--dangerously-skip-permissions", "--resume", "sess-new")
    with pytest.raises(AgentDeliveryError, match="contradicts the recorded session"):
        sessions.anchor("lead", session="sess-new")
    assert sessions.get("lead").to_document() == before


def test_anchor_capture_counts_a_spec_only_session_and_keeps_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: capture replaces the spec, but
    # the old spec's conversation still binds. A caller or argv naming
    # another one is a new-conversation rebind, and a capture whose
    # argv names none must not erase the sole recorded conversation.
    sessions, fake, pane = foreign(
        tmp_path, monkeypatch, harness="claude",
        command_line=(CLAUDE, "--dangerously-skip-permissions"))
    adopt(sessions, pane, tmp_path, harness="claude")
    record = sessions.get("lead")
    assert record.launch_spec is not None and record.native_session is None
    record.set_launch_spec({**record.launch_spec, "native_session": {
        "agent": "claude", "value": "sess-old", "source": "caller"}})
    sessions._save(record)
    before = sessions.get("lead").to_document()
    with pytest.raises(AgentDeliveryError, match="contradicts the recorded session"):
        sessions.anchor("lead", session="sess-new")
    fake.command_lines[500] = (
        CLAUDE, "--dangerously-skip-permissions", "--resume", "sess-new")
    with pytest.raises(AgentDeliveryError, match="contradicts the recorded session"):
        sessions.anchor("lead")
    assert sessions.get("lead").to_document() == before

    fake.command_lines[500] = (
        CLAUDE, "--dangerously-skip-permissions", "--model", "opus")
    sessions.anchor("lead")
    record = sessions.get("lead")
    assert record.launch_spec is not None
    assert record.launch_spec["argv"] == [
        "--dangerously-skip-permissions", "--model", "opus"]
    assert record.launch_spec["native_session"] == {
        "agent": "claude", "value": "sess-old", "source": "caller"}
    record.goal_session_id = "sess-other"
    sessions._save(record)
    before = sessions.get("lead").to_document()
    with pytest.raises(AgentDeliveryError, match="native session disagreement"):
        sessions.anchor("lead")
    assert sessions.get("lead").to_document() == before


@pytest.mark.parametrize("schema", ["v2", "v3"])
def test_a_nested_new_conversation_rebind_aligns_its_goal_session_and_heals_a_stale_one(
    schema: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: v2 keeps an asserted session in
    # goal_session_id alone and decoding v3 copies the native session
    # there, so migrating through an authorised rebind carried the old
    # id into the flat record. Repeating the rebind is also the live
    # remedy for a record written before the writer aligned it; no
    # revive or restart guesses instead.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    if schema == "v2":
        nested["session_agent"] = nested["session_value"] = None
        nested["goal_session_id"] = "session-1"
    else:
        nested["schema"] = "agentctl-session/v3"
        nested["native_session"] = {
            "schema": "agentctl-native-session/v1",
            "agent": nested.pop("session_agent"),
            "value": nested.pop("session_value"),
            "source": "observed",
        }
        nested["goal"] = {
            "schema": "agentctl-goal/v1",
            "objective": nested.pop("goal"),
            "message_id": nested.pop("goal_message_id"),
            "native_command": nested.pop("goal_command"),
        }
        for key in ("goal_delivery", "goal_session_id", "goal_messages"):
            nested.pop(key)
    path.write_text(json.dumps(nested), encoding="utf-8")
    record = manager.get("worker")
    assert record.goal_session_id == "session-1" and record.pane_id is not None
    process = fake.harness_identity(record.pane_id, "codex")
    assert process is not None
    monkeypatch.setattr(
        fake, "process_liveness",
        lambda expected: "alive" if expected == process else "unknown", raising=False)
    fake.command_lines[process.pid] = (
        "/usr/local/bin/codex", "resume", "sess-new", *record.arguments)
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], session_agent="codex", session_value="sess-new")

    result = manager.anchor_new_conversation("worker", "sess-new")

    saved = manager.get("worker")
    assert result["migrated_from"] == f"agentctl-session/{schema}"
    assert saved.goal_session_id == saved.session_value == "sess-new"
    assert saved.native_session is not None and saved.native_session["value"] == "sess-new"
    assert saved._unknown["former_sessions"] == ["session-1"]
    saved.goal_session_id = "session-1"  # as the unaligned writer left it
    manager._save(saved)
    manager.anchor_new_conversation("worker", "sess-new")
    assert manager.get("worker").goal_session_id == "sess-new"


def test_anchor_drops_a_stale_spec_when_the_replaced_harness_is_unreadable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, pane = foreign(tmp_path, monkeypatch, command_line=(CODEX, "resume", "one"))
    adopt(sessions, pane, tmp_path)
    assert sessions.get("lead").launch_spec is not None
    assert sessions.get("lead").native_session is None
    fake.harness_pids[pane] = 501
    result = sessions.anchor("lead", replace=True)
    assert result["replaced"] is True and result["launch_spec_source"] is None
    record = sessions.get("lead")
    assert record.launch_spec is None
    # #1603 agentctl-orphaned-harness: no caller named it, but the spec
    # being dropped held the sole conversation, so the record keeps it.
    assert record.native_session is not None and record.native_session["value"] == "one"
    with pytest.raises(AgentDeliveryError, match="--session-id cannot be recorded"):
        sessions.anchor("lead", session="one")


def test_anchor_replace_unreadable_counts_the_spec_it_drops(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: a changed, unreadable harness
    # drops its stale spec, so the caller session is checked against
    # that spec before the drop and recorded on the record itself.
    sessions, fake, pane = foreign(tmp_path, monkeypatch, command_line=(CODEX, "resume", "one"))
    adopt(sessions, pane, tmp_path)
    assert sessions.get("lead").native_session is None
    fake.harness_pids[pane] = 501
    before = sessions.get("lead").to_document()
    with pytest.raises(AgentDeliveryError, match="contradicts the recorded session"):
        sessions.anchor("lead", replace=True, session="other")
    assert sessions.get("lead").to_document() == before
    result = sessions.anchor("lead", replace=True, session="one")
    assert result["replaced"] is True and result["launch_spec_source"] is None
    record = sessions.get("lead")
    assert record.launch_spec is None
    assert record.native_session is not None and record.native_session["value"] == "one"


def test_revive_replays_an_adopted_spec_as_an_owned_agent_and_leaves_the_old_pane(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, pane = foreign(tmp_path, monkeypatch, command_line=(
        CODEX, "resume", "lead-conversation", "--no-alt-screen", "--model", "gpt",
        "--dangerously-bypass-approvals-and-sandbox",
    ))
    adopt(sessions, pane, tmp_path)
    old = sessions.get("lead")
    kill(fake, monkeypatch, old)
    plan = sessions.revive("lead", dry_run=True)
    assert plan["action"] == "revive", plan
    result = sessions.revive("lead")
    expected = ("resume", "lead-conversation", "--no-alt-screen", "--model", "gpt",
                "--dangerously-bypass-approvals-and-sandbox")
    assert fake.launched[-1][0:2] == ("lead", "codex") and fake.launched[-1][3] == expected
    new = sessions.get("lead")
    assert new.adapter == "herdr" and new.arguments == list(expected) and new.resume == "lead-conversation"
    assert new.foreign_shell_identity is None and new.harness_anchor is not None
    spec = new.launch_spec
    assert spec is not None and spec["source"] == "revive" and spec["argv"] == list(expected)
    assert spec["workspace_label"] == "subagents"
    assert result["pane_closed"] is False and result["tab_closed"] is False and fake.closed == []
    archived = json.loads((Path(str(result["archive"])) / "agent.json").read_text())
    assert archived["adapter"] == "herdr-foreign" and archived["lifecycle"] == "stopped"


def test_revive_refuses_a_spec_whose_program_is_not_the_harness(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, pane = foreign(tmp_path, monkeypatch, harness="claude",
                                   command_line=("/usr/bin/node", "/opt/cli.js", "--resume", "x"))
    adopt(sessions, pane, tmp_path, harness="claude")
    kill(fake, monkeypatch, sessions.get("lead"))
    assert "is not the claude harness" in cast(str, sessions.revive("lead", dry_run=True)["reason"])
    assert fake.launched == []


def test_record_with_a_malformed_spec_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager._directory("worker") / "agent.json"
    document = json.loads(path.read_text())
    document["launch_spec"]["argv"] = ["", "x"]
    path.write_text(json.dumps(document))
    with pytest.raises(AgentDeliveryError, match=r"invalid launch spec \(argv\)"):
        manager.get("worker")


def test_launch_spec_keys_a_newer_agentctl_added_survive_a_rewrite(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #813 agent-record-schema-forward-compat: the spec and its native session.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager._directory("worker") / "agent.json"
    document = json.loads(path.read_text())
    document["launch_spec"]["future_spec_field"] = {"replay": "hint"}
    if isinstance(document["launch_spec"]["native_session"], dict):
        document["launch_spec"]["native_session"]["future_native_field"] = 2
    path.write_text(json.dumps(document))
    manager.pause("worker", paused=True)
    assert json.loads(path.read_text())["launch_spec"] == document["launch_spec"]
    spec = dict(document["launch_spec"], native_session={
        "agent": "codex", "value": "x", "source": "argv", "future": True,
    })
    assert launch_spec.validate(spec, harness="codex", label="test") == spec
    missing = dict(spec)
    missing.pop("workspace_label")
    with pytest.raises(AgentDeliveryError, match=r"invalid launch spec \(fields\)"):
        launch_spec.validate(missing, harness="codex", label="test")


def test_wrkslots_comes_from_the_environment_then_project_configuration_then_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from .test_agentctl_sessions import _write_profiles
    configured = tmp_path / "configured-wrkslots"
    _write_profiles(tmp_path, {})
    path = tmp_path / ".agentctl" / "profiles.json"
    document = json.loads(path.read_text())
    document["wrkslots"] = str(configured)
    path.write_text(json.dumps(document))
    monkeypatch.delenv("AGENTCTL_WRKSLOTS_BIN", raising=False)
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    registry = tmp_path / ".agentctl"
    assert profiles.wrkslots_for_registry(registry) == str(configured)
    assert wrkslots_executable(registry) == str(configured)
    assert wrkslots_executable(None) is None
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", "/explicit/wrkslots")
    assert wrkslots_executable(registry) == "/explicit/wrkslots"
    # The manager runs in the project directory, so whatever names it is
    # settled from where this command stands first — which is where -C
    # left it. A relative path handed over as written would name the
    # project's copy, and a bare name would be looked up on a PATH whose
    # relative entries mean something else there.
    work = tmp_path / "work"
    (work / "bin").mkdir(parents=True)
    for name in ("my-wrkslots", "wrkslots"):
        (work / "bin" / name).write_text("#!/bin/sh\n")
        (work / "bin" / name).chmod(0o755)
    monkeypatch.chdir(work)
    here = Path.cwd()
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", "./bin/../bin/my-wrkslots")
    # The `..` stays: os.path.abspath would fold it through a link.
    assert wrkslots_executable(registry) == str(here / "bin/../bin/my-wrkslots")
    monkeypatch.setenv("PATH", "bin")
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", "my-wrkslots")
    assert wrkslots_executable(registry) == str(here / "bin/my-wrkslots")
    monkeypatch.delenv("AGENTCTL_WRKSLOTS_BIN")
    assert wrkslots_executable(None) == str(here / "bin/wrkslots")
    # A variable that names nothing usable doesn't fall through to the
    # project's copy or to the wrkslots on PATH, as it never did.
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", "no-such-slot-manager")
    assert wrkslots_executable(registry) is None
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", "./missing/wrkslots")
    assert wrkslots_executable(registry) == str(here / "missing/wrkslots")
    document["wrkslots"] = "relative/wrkslots"
    path.write_text(json.dumps(document))
    with pytest.raises(AgentDeliveryError, match="absolute path"):
        profiles.wrkslots_for_registry(registry)


@pytest.mark.parametrize(("harness", "argv", "replayed"), [
    ("claude", ["--session-id", "old", "--fork-session", "--effort", "max"], ["--resume", "new", "--effort", "max"]),
    ("claude", ["--resume=old", "--continue"], ["--resume", "new"]),
    ("codex", ["resume", "old", "--no-alt-screen"], ["resume", "new", "--no-alt-screen"]),
    ("codex", ["--no-alt-screen"], ["resume", "new", "--no-alt-screen"]),
    ("muse", ["--model", "m", "resume", "old"], ["--model", "m", "resume", "new"]),
])
def test_replay_replaces_every_conversation_selector_with_one_resume(
    harness: str, argv: list[str], replayed: list[str],
) -> None:
    assert list(launch_spec.replay_arguments(harness, argv, "new")) == replayed


@pytest.mark.parametrize(("harness", "argv"), [
    ("claude", ["--resume", "--model", "x"]),
    ("claude", ["-cfoo"]),
    ("codex", ["resume", "--last"]),
    ("codex", ["--model", "m", "resume", "x"]),
    ("muse", ["resume", "x", "--model", "m"]),
    ("bash", []),
])
def test_replay_refuses_selectors_it_cannot_reproduce(harness: str, argv: list[str]) -> None:
    with pytest.raises(AgentDeliveryError):
        launch_spec.replay_arguments(harness, argv, "new")


def test_argv_conversation_refuses_two_different_conversations() -> None:
    assert launch_spec.argv_conversation("claude", ["-r", "same", "--resume=same"]) == "same"
    with pytest.raises(AgentDeliveryError, match="more than one conversation"):
        launch_spec.argv_conversation("claude", ["--resume=one", "-rtwo"])


def failed_codex_launch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[Sessions, FakeManagedClient, AgentRecord]:
    """A resumed Codex launch whose readiness wait failed while the harness came up anyway."""
    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    fake = FakeManagedClient()
    sessions = Sessions(cast(HerdrClient, fake), tmp_path / "registry")
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError):
        sessions.start("liteinst", cwd=str(tmp_path), harness="codex", resume="goal-conversation")
    record = sessions.get("liteinst")
    assert record.lifecycle == "launch_failed" and record.pane_id is not None
    fake.infos[record.pane_id] = replace(fake.infos[record.pane_id], agent="codex", status="working",
                                         session_agent="codex", session_value="goal-conversation")
    return sessions, fake, record


def test_promote_accepts_a_herdr_pane_record_of_a_live_harness(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The standard Muse record adapter is "herdr-pane"; a launch_failed one
    # whose pane proves live promotes like a native launch (#1893).
    sessions, fake, record = failed_codex_launch(tmp_path, monkeypatch)
    sessions._save(replace(record, adapter="herdr-pane"))
    result = sessions.promote("liteinst", expected_token=record.token)
    promoted = sessions.get("liteinst")
    assert result["promoted"] is True and promoted.lifecycle == "running"
    assert fake.closed == [] and fake.submitted == []


def test_promote_pins_a_live_harness_behind_a_failed_launch_without_touching_its_tab(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, record = failed_codex_launch(tmp_path, monkeypatch)
    result = sessions.promote("liteinst", expected_token=record.token)
    promoted = sessions.get("liteinst")
    assert result["promoted"] is True and promoted.lifecycle == "running" and promoted.error is None
    assert promoted.harness_anchor is not None and promoted.terminal_id is not None
    assert promoted.session_value == "goal-conversation" and promoted.token == record.token
    assert fake.closed == [] and len(fake.launched) == 1 and fake.submitted == []
    with pytest.raises(AgentDeliveryError, match="applies to a launch_failed record"):
        sessions.promote("liteinst")


@pytest.mark.parametrize(
    "failure", ["absent", "other-harness", "other-session", "goal-session", "spec-session",
                "renamed", "token"])
def test_promote_refuses_unless_the_launched_harness_is_provably_there(
    failure: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, record = failed_codex_launch(tmp_path, monkeypatch)
    pane = cast(str, record.pane_id)
    if failure == "absent":
        fake.infos[pane] = replace(fake.infos[pane], agent=None, status="unknown",
                                   session_agent=None, session_value=None)
    elif failure == "other-harness":
        fake.infos[pane] = replace(fake.infos[pane], agent="claude", session_agent=None, session_value=None)
    elif failure == "other-session":
        fake.infos[pane] = replace(fake.infos[pane], session_value="another-conversation")
    elif failure == "goal-session":
        # #1603 agentctl-orphaned-harness: capture must not fill the top
        # field over a goal session naming another conversation.
        assert record.launch_spec is not None
        record.native_session = record.resume = None
        record.goal_session_id = "another-conversation"
        record.set_launch_spec({**record.launch_spec, "native_session": None})
        sessions._save(record)
    elif failure == "spec-session":
        # #1603 agentctl-orphaned-harness: the spec binds capture too.
        assert record.launch_spec is not None
        record.native_session = record.resume = record.goal_session_id = None
        record.session_agent = record.session_value = None
        record.set_launch_spec({**record.launch_spec, "native_session": {
            "agent": "codex", "value": "another-conversation", "source": "caller"}})
        sessions._save(record)
    elif failure == "renamed":
        fake.launched = [("someone", *entry[1:]) for entry in fake.launched]
    with pytest.raises((AgentDeliveryError, HerdrUnavailable)):
        sessions.promote("liteinst", expected_token="stale" if failure == "token" else None)
    assert sessions.get("liteinst").lifecycle == "launch_failed"


def test_promote_without_a_report_keeps_a_sole_observed_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: capture that learns no session
    # must not clear the only selector the record holds.
    sessions, fake, record = failed_codex_launch(tmp_path, monkeypatch)
    pane = cast(str, record.pane_id)
    assert record.launch_spec is not None
    record.native_session = record.resume = record.goal_session_id = None
    record.session_agent, record.session_value = "codex", "sole-conversation"
    record.set_launch_spec({**record.launch_spec, "native_session": None})
    sessions._save(record)
    fake.infos[pane] = replace(fake.infos[pane], session_agent=None, session_value=None)
    sessions.promote("liteinst", expected_token=record.token)
    promoted = sessions.get("liteinst")
    assert (promoted.session_agent, promoted.session_value) == ("codex", "sole-conversation")


@pytest.mark.parametrize(
    "command",
    ["restore", "restore-teams", "install-units", "watch", "watch-agents", "tabs", "hold", "coordinator", "manage", "set", "solo", "tree",
     "progress", "services", "team"])
def test_rust_only_restore_commands_are_refused_by_this_edition(
    command: str, capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl import cli
    assert cli.main(["--registry", "/nonexistent/.agentctl", command, "--once"]) == 2
    assert f"{command} is implemented only by the Rust edition" in capsys.readouterr().err


def test_start_without_declared_effort_is_refused_like_the_rust_edition(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    # #1216 parity (owner rule 319: effort is always declared): the Rust
    # edition refuses a launch with no profile or --effort effort, rc 2,
    # before any Herdr contact; this edition must say the same.
    from agentctl import cli
    assert cli.main([
        "--registry", str(tmp_path / "registry"), "start", "worker",
        "--cwd", str(tmp_path),
    ]) == 2
    assert capsys.readouterr().err == (
        'agentctl: no reasoning effort declared for harness "codex" '
        "(mode interactive): declare reasoning_effort in the launch "
        "profile or pass --effort LEVEL (accepted levels: minimal, low, "
        "medium, high, xhigh, max, ultra)\n"
    )
    assert cli.main([
        "--registry", str(tmp_path / "registry"), "start", "worker",
        "--cwd", str(tmp_path), "--harness", "claude", "--mode", "headless",
    ]) == 2
    assert capsys.readouterr().err == (
        'agentctl: no reasoning effort declared for harness "claude" '
        "(mode headless): declare reasoning_effort in the launch "
        "profile or pass --effort LEVEL (accepted levels: low, medium, "
        "high, xhigh, max)\n"
    )


def test_revive_fresh_is_a_rust_only_flag_in_this_edition() -> None:
    # agent-utils-986 parity note: same-pane reuse and revive --fresh are
    # Rust-edition behaviour; this edition refuses the flag by name.
    from agentctl import cli
    with pytest.raises(SystemExit) as refused:
        cli.main(["--registry", "/nonexistent/.agentctl", "revive", "worker", "--fresh"])
    assert refused.value.code == 2


def relay_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, harness: str = "codex",
) -> tuple[Sessions, FakeManagedClient, CustomProcessIdentity]:
    """A Codex harness started behind a root slot relay, its process pinned at launch."""
    from .test_agentctl_sessions import _fake_wrkslots, setup as sessions_setup
    sessions, fake, _calls = sessions_setup(tmp_path, monkeypatch)
    identity = CustomProcessIdentity(
        version=1, boot_id="00000000-0000-4000-8000-000000000000", pid=4242,
        starttime_ticks=7, executable_device=1, executable_inode=2,
    )

    def start_relay(kind: str, pane_id: str, line: str, *, timeout: float = 30.0,
                    on_observed: object = None, **hooks: object) -> CustomProcessIdentity:
        assert callable(on_observed)
        on_observed(identity)
        return identity

    def report(pane: str, kind: str, state: str) -> None:
        fake.infos[pane] = replace(fake.infos[pane], agent=kind, status=state)

    monkeypatch.setattr(fake, "start_relay_agent", start_relay, raising=False)
    monkeypatch.setattr(fake, "_harness_executable", lambda kind: f"/opt/bin/{kind}", raising=False)
    monkeypatch.setattr(fake, "verify_relay_harness", lambda pane, expected: None, raising=False)
    monkeypatch.setattr(fake, "explain_agent", lambda pane: (harness, "idle"), raising=False)
    monkeypatch.setattr(fake, "report_pane_agent", report, raising=False)
    monkeypatch.setattr(fake, "process_liveness",
                        lambda expected: "alive" if expected == identity else "unknown", raising=False)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(tmp_path, tmp_path, "root")))
    holding = tmp_path / "project"
    holding.mkdir()
    sessions.start_session("worker", cwd=str(tmp_path), harness=harness, slot="s1",
                           slot_project=str(holding))
    return sessions, fake, identity


def test_a_relay_launch_records_its_spec_and_anchor_backfills_one_from_the_pinned_process(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, identity = relay_worker(tmp_path, monkeypatch)
    record = sessions.get("worker")
    spec = record.launch_spec
    assert spec is not None and spec["source"] == "start" and spec["executable"] == "/opt/bin/codex"
    assert spec["argv"] == record.arguments
    assert (spec["slot"], spec["slot_isolation"]) == ("s1", "root")
    # A record written before launch specs existed: anchor reads the pinned process.
    record.set_launch_spec(None)
    sessions._save(record)
    fake.command_lines[identity.pid] = ("/opt/bin/codex", *record.arguments)
    result = sessions.anchor("worker")
    assert result["launch_spec_source"] == "anchor" and result["replaced"] is False
    backfilled = sessions.get("worker")
    assert backfilled.custom_process_identity == identity
    assert backfilled.launch_spec is not None and backfilled.launch_spec["argv"] == record.arguments
    del fake.command_lines[identity.pid]
    with pytest.raises(AgentDeliveryError, match="cannot read the command line"):
        sessions.anchor("worker")
    monkeypatch.setattr(fake, "process_liveness", lambda expected: "dead", raising=False)
    with pytest.raises(AgentDeliveryError, match="not provably alive"):
        sessions.anchor("worker")


def test_custom_anchor_records_a_caller_session_on_the_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: as in plain anchor, a custom
    # pane's caller session is not the spec's sole copy.
    sessions, fake, identity = relay_worker(tmp_path, monkeypatch)
    record = sessions.get("worker")
    record.native_session = record.resume = record.goal_session_id = None
    record.session_agent = record.session_value = None
    record.set_launch_spec(None)
    sessions._save(record)
    fake.command_lines[identity.pid] = ("/opt/bin/codex", *record.arguments)
    sessions.anchor("worker", session="relay-conversation")
    saved = sessions.get("worker")
    assert saved.native_session is not None
    assert saved.native_session["value"] == "relay-conversation"
    assert saved.launch_spec is not None
    assert cast(dict[str, str], saved.launch_spec["native_session"])["value"] == "relay-conversation"


def test_anchor_replace_pins_a_hand_resumed_claude_behind_a_relay(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, identity = relay_worker(tmp_path, monkeypatch, harness="claude")
    record = sessions.get("worker")
    assert record.launch_spec is not None
    native = record.launch_spec["native_session"]
    assert isinstance(native, dict)
    recorded_session = native["value"]
    record.custom_process_identity = replace(identity, pid=9999)
    record.native_session = None
    record.session_value = None
    record.resume = None
    # #1603 agentctl-orphaned-harness: a goal session alone still names
    # the recorded conversation this re-pin must resume.
    record.goal_session_id = "sess-old"
    sessions._save(record)
    monkeypatch.setattr(fake, "process_liveness",
                        lambda expected: "alive" if expected == identity else "unknown", raising=False)
    monkeypatch.setattr(fake, "relay_process", lambda pane: identity, raising=False)
    fake.command_lines[identity.pid] = (
        "/usr/local/bin/claude", *record.arguments, "--resume", recorded_session,
    )
    with pytest.raises(AgentDeliveryError, match="not provably alive"):
        sessions.anchor("worker")
    with pytest.raises(AgentDeliveryError, match="contradicts the recorded session"):
        sessions.anchor("worker", replace=True)
    record.goal_session_id = None
    sessions._save(record)
    result = sessions.anchor("worker", replace=True)
    assert result["replaced"] is True
    saved = sessions.get("worker")
    assert saved.custom_process_identity == identity
    assert saved.native_session is not None and saved.native_session["value"] == recorded_session


def test_anchor_replace_refuses_a_hand_resume_against_a_spec_only_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the spec being replaced is the
    # sole copy of the recorded conversation when its argv names none,
    # as a caller-named anchor leaves it. A hand resume of another
    # conversation is not the authorised new-conversation rebind.
    sessions, fake, identity = relay_worker(tmp_path, monkeypatch, harness="claude")
    record = sessions.get("worker")
    assert record.launch_spec is not None
    record.custom_process_identity = replace(identity, pid=9999)
    record.native_session = record.resume = record.goal_session_id = None
    record.session_agent = record.session_value = None
    record.set_launch_spec({**record.launch_spec,
                            "argv": ["--dangerously-skip-permissions"],
                            "native_session": {"agent": "claude", "value": "sess-spec",
                                               "source": "caller"}})
    sessions._save(record)
    monkeypatch.setattr(fake, "process_liveness",
                        lambda expected: "alive" if expected == identity else "unknown",
                        raising=False)
    monkeypatch.setattr(fake, "relay_process", lambda pane: identity, raising=False)
    fake.command_lines[identity.pid] = (
        "/usr/local/bin/claude", "--dangerously-skip-permissions",
        "--resume", "sess-new")
    before = sessions.get("worker").to_document()
    with pytest.raises(AgentDeliveryError, match="contradicts the recorded session"):
        sessions.anchor("worker", replace=True)
    assert sessions.get("worker").to_document() == before
    fake.command_lines[identity.pid] = (
        "/usr/local/bin/claude", "--dangerously-skip-permissions",
        "--resume", "sess-spec")
    assert sessions.anchor("worker", replace=True)["replaced"] is True
    saved = sessions.get("worker")
    assert saved.native_session is not None and saved.native_session["value"] == "sess-spec"
    assert saved.launch_spec is not None
    assert cast(dict[str, str], saved.launch_spec["native_session"])["value"] == "sess-spec"


def _resumed_elsewhere(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[Sessions, FakeManagedClient, str]:
    """A relay Claude whose record and queue route by session ``sess-old`` while its pinned
    process now resumes ``sess-new`` (#1020 agentctl-rebind-queue-target)."""
    from agentctl import agent
    sessions, fake, identity = relay_worker(tmp_path, monkeypatch, harness="claude")
    record = sessions.get("worker")
    queue = sessions._queue("worker")
    pane_bound = record.target()
    record.session_agent, record.session_value = "claude", "sess-old"
    record.native_session = _native_session("claude", "sess-old", "observed")
    record.resume = None
    sessions._save(record)
    agent.rebind_queue(queue, pane_bound, record.target())
    monkeypatch.setattr(fake, "relay_process", lambda pane: identity, raising=False)
    fake.command_lines[identity.pid] = (
        "/usr/local/bin/claude", *record.arguments, "--resume", "sess-new",
    )
    return sessions, fake, queue


def test_a_new_conversation_rebind_moves_the_queue_and_holds_old_prompts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import agent
    sessions, _fake, queue = _resumed_elsewhere(tmp_path, monkeypatch)
    agent.enqueue(queue, "an instruction for the old conversation", message_id="old-1")
    before = sessions.get("worker").to_document()
    with pytest.raises(AgentDeliveryError, match=r"1 prompt\(s\) .* old-1 \(queued .*--cancel-pending"):
        sessions.anchor_new_conversation("worker", "sess-new")
    with pytest.raises(AgentDeliveryError, match="cannot cancel queued prompts"):
        sessions.anchor_new_conversation("worker", "sess-new", "cancel")
    assert sessions.get("worker").to_document() == before
    assert json.loads(Path(queue, "target.json").read_text())["kind"] == "session"

    result = sessions.anchor_new_conversation("worker", "sess-new", "deliver")
    assert result["routing"] == "pane"
    rebound = result["queue_rebound_from"]
    assert isinstance(rebound, dict) and rebound["value"] == "sess-old"
    assert result["pending"] == [
        {"message_id": "old-1", "queued_at_ms": agent.pending_prompts(queue)[0][1], "action": "kept"},
    ]
    saved = sessions.get("worker")
    assert saved.session_value is None
    # #1603 agentctl-orphaned-harness: an observed record gains no
    # asserted goal pin from the rebind.
    assert saved.goal_session_id is None
    binding = json.loads(Path(queue, "target.json").read_text())
    assert binding["kind"] == "pane" and binding["pane_id"] == saved.pane_id
    assert agent.queue_binding_mismatch(queue, saved.target()) is None
    assert "queue_binding_mismatch" not in sessions.status("worker")


def test_a_new_conversation_rebind_histories_every_former_selector(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the authorised rebind is also the
    # repair for a record whose selectors disagree, so taking only the
    # first selector as the former session erased the goal and spec ids
    # it aligned over.
    sessions, _fake, _queue = _resumed_elsewhere(tmp_path, monkeypatch)
    record = sessions.get("worker")
    assert record.launch_spec is not None
    record.resume = "sess-old"
    record.goal_session_id = "sess-goal"
    record.set_launch_spec({**record.launch_spec, "native_session": {
        "agent": "claude", "value": "sess-spec", "source": "caller"}})
    record._unknown["former_sessions"] = ["sess-earlier", "sess-goal"]
    sessions._save(record)

    sessions.anchor_new_conversation("worker", "sess-new")

    saved = sessions.get("worker")
    assert saved._unknown["former_sessions"] == [
        "sess-earlier", "sess-goal", "sess-old", "sess-spec"]
    assert saved.native_session is not None
    assert saved.native_session["value"] == saved.resume == "sess-new"
    assert saved.goal_session_id == "sess-new" and saved.session_value is None
    assert saved.launch_spec is not None
    assert cast(dict[str, str], saved.launch_spec["native_session"])["value"] == "sess-new"


def test_status_names_a_record_and_queue_target_mismatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _queue = _resumed_elsewhere(tmp_path, monkeypatch)
    record = sessions.get("worker")
    record.session_value = "sess-new"
    record.native_session = _native_session("claude", "sess-new", "asserted")
    sessions._save(record)
    problem = sessions.status("worker")["queue_binding_mismatch"]
    assert isinstance(problem, dict)
    queue_side, record_side = problem["queue"], problem["record"]
    assert isinstance(queue_side, dict) and queue_side["value"] == "sess-old"
    assert isinstance(record_side, dict) and record_side["value"] == "sess-new"
    assert "--new-conversation" in str(problem["fix"])


def test_promote_marks_a_failed_relay_launch_running_when_its_pinned_harness_runs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _identity = relay_worker(tmp_path, monkeypatch)
    record = sessions.get("worker")
    record.lifecycle, record.error, record.pane_reported_by_agentctl = "launch_failed", "timed out", False
    sessions._save(record)
    result = sessions.promote("worker", expected_token=record.token)
    promoted = sessions.get("worker")
    assert result["promoted"] is True and promoted.lifecycle == "running" and promoted.error is None
    assert promoted.pane_reported_by_agentctl is True and fake.closed == []
    promoted.lifecycle = "launch_failed"
    sessions._save(promoted)
    monkeypatch.setattr(fake, "explain_agent", lambda pane: ("claude", "idle"), raising=False)
    with pytest.raises((AgentDeliveryError, HerdrUnavailable)):
        sessions.promote("worker")
    assert sessions.get("worker").lifecycle == "launch_failed"



def _promote_journal(sessions: Sessions, record: AgentRecord, **extra: object) -> Path:
    restarts = sessions.registry / ".restarts"
    restarts.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = restarts / f"{record.token}.json"
    path.write_text(json.dumps({
        "schema": "agentctl-restart/v1", "name": record.name,
        "token": record.token, "phase": "handoff", "session": "fresh-session",
        "harness_switch": {"from": "muse", "harness": record.harness,
                           "profile": "fast", "session": "fresh-session"},
        **extra}), encoding="utf-8")
    return path


def test_an_explicit_promote_refuses_a_pinned_record_and_names_the_owed_handoff(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Promote launches and resumes nothing, but it rewrites the
    # record, and the journal pins those exact bytes until its
    # rerun completes. The pin wins in both shapes, and this
    # edition has neither verb either way, so its refusal names
    # the owed handoff and the Rust rerun rather than a generic
    # journal.
    (tmp_path / "native").mkdir()
    sessions, _fake, record = failed_codex_launch(tmp_path / "native", monkeypatch)
    journal = _promote_journal(sessions, record)
    owed = journal.read_bytes()
    with pytest.raises(AgentDeliveryError) as refused:
        sessions.promote("liteinst", expected_token=record.token)
    error = str(refused.value)
    assert "promote refused" in error and "handoff is still owed" in error, error
    assert "--switch-profile fast" in error and "Rust edition" in error, error
    assert "--orientation-inspected" in error, error
    assert "nothing was changed" in error, error
    assert journal.read_bytes() == owed
    assert sessions.get("liteinst").lifecycle == "launch_failed"
    with pytest.raises(AgentDeliveryError, match="interrupted harness switch"):
        sessions.restart("liteinst")

    (tmp_path / "relay").mkdir()
    sessions, _fake, _identity = relay_worker(tmp_path / "relay", monkeypatch)
    record = sessions.get("worker")
    record.lifecycle, record.error, record.pane_reported_by_agentctl = (
        "launch_failed", "timed out", False)
    sessions._save(record)
    journal = _promote_journal(
        sessions, record, replace={"brief": "b", "message_id": "brief-1"})
    owed = journal.read_bytes()
    with pytest.raises(AgentDeliveryError) as refused:
        sessions.promote("worker", expected_token=record.token)
    error = str(refused.value)
    assert "promote refused" in error and "interrupted replace" in error, error
    assert "handoff is still owed" in error, error
    assert "agentctl replace worker" in error and "Rust edition" in error, error
    assert "--brief-inspected" in error, error
    assert journal.read_bytes() == owed
    assert sessions.get("worker").lifecycle == "launch_failed"


def test_deliver_while_working_reaches_a_working_claude_behind_a_root_slot_relay(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import agentctl.subagents as subagents_module
    from agentctl.submission import SubmissionReceipt, withdraw_requested

    sessions, fake, _identity = relay_worker(tmp_path, monkeypatch, harness="claude")
    monkeypatch.setattr(fake, "explain_agent", lambda pane: ("claude", "working"), raising=False)
    typed: list[tuple[str, bool]] = []

    def submit(terminal: object, pane_id: str, harness: str, text: str) -> SubmissionReceipt:
        typed.append((text, withdraw_requested()))
        fake.transcripts.setdefault(pane_id, []).append(text)
        return SubmissionReceipt("Enter", 1, 0.1, "agent queue marker is visible")

    monkeypatch.setattr(subagents_module, "submit_verified", submit)
    monkeypatch.setattr(fake, "relay_process", lambda pane: _identity, raising=False)
    with pytest.raises(AgentDeliveryError):
        sessions.send("worker", "steer the busy lane", ready_timeout=0)
    assert typed == []
    result = sessions.drain("worker", ready_timeout=0, deliver_while_working=True)
    assert len(result.delivered) == 1, result
    assert typed == [("steer the busy lane", True)]


#: An empty Codex composer with a recognised footer and no running turn.
_RELAY_CODEX_IDLE = "• Done.\n\n» \x1b[2mAsk Codex to do anything\x1b[0m\n  ? for shortcuts\n"
#: A Codex turn in progress, with its empty composer below the progress row.
_RELAY_CODEX_WORKING = (
    "• Working (12s • esc to interrupt)\n\n» \x1b[2mAsk Codex to do anything\x1b[0m\n"
    "  ? for shortcuts\n"
)


def _relay_codex_screen(
    monkeypatch: pytest.MonkeyPatch, fake: FakeManagedClient, screen: list[str],
) -> None:
    monkeypatch.setattr(fake, "read_screen", lambda pane: screen[0], raising=False)
    monkeypatch.setattr(fake, "read", lambda pane, *, source, lines: screen[0])


def test_a_relayed_codex_that_herdr_reads_as_unknown_is_idle_on_an_empty_composer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Herdr's Codex rules have no idle verdict: `agent explain` reports an idle Codex as unknown
    # (codex_state_ambiguous). The screen decides, as for a native Codex pane.
    import agentctl.subagents as subagents_module
    from agentctl.submission import SubmissionReceipt

    sessions, fake, identity = relay_worker(tmp_path, monkeypatch)
    monkeypatch.setattr(fake, "explain_agent", lambda pane: ("codex", "unknown"), raising=False)
    monkeypatch.setattr(fake, "relay_process", lambda pane: identity, raising=False)
    screen = ["• Done.\n\n» unsent draft\n  ? for shortcuts\n"]
    _relay_codex_screen(monkeypatch, fake, screen)
    typed: list[str] = []

    def submit(terminal: object, pane_id: str, harness: str, text: str) -> SubmissionReceipt:
        typed.append(text)
        fake.transcripts.setdefault(pane_id, []).append(text)
        return SubmissionReceipt("Enter", 1, 0.1, "prompt text appeared above the composer")

    monkeypatch.setattr(subagents_module, "submit_verified", submit)
    with pytest.raises(AgentDeliveryError, match="last status=unknown"):
        sessions.send("worker", "first relay prompt", ready_timeout=0)
    assert typed == []
    screen[0] = _RELAY_CODEX_IDLE
    result = sessions.drain("worker", ready_timeout=0)
    assert len(result.delivered) == 1, result
    assert typed == ["first relay prompt"]


def test_a_working_relayed_codex_takes_a_follow_up_that_steers_its_turn(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    import agentctl.subagents as subagents_module
    from agentctl.submission import SubmissionReceipt, followup_requested

    sessions, fake, identity = relay_worker(tmp_path, monkeypatch)
    monkeypatch.setattr(fake, "explain_agent", lambda pane: ("codex", "working"), raising=False)
    monkeypatch.setattr(fake, "relay_process", lambda pane: identity, raising=False)
    _relay_codex_screen(monkeypatch, fake, [_RELAY_CODEX_WORKING])
    typed: list[tuple[str, bool]] = []

    def submit(terminal: object, pane_id: str, harness: str, text: str) -> SubmissionReceipt:
        typed.append((text, followup_requested()))
        fake.transcripts.setdefault(pane_id, []).append(text)
        return SubmissionReceipt("Enter", 1, 0.1, "agent reports an active turn")

    monkeypatch.setattr(subagents_module, "submit_verified", submit)
    result = sessions.send("worker", "steer one", ready_timeout=0)
    assert len(result.delivered) == 1, result
    result = sessions.send("worker", "steer two", ready_timeout=0, deliver_while_working=True)
    assert len(result.delivered) == 1, result
    assert typed == [("steer one", True), ("steer two", True)]


def test_a_goal_for_a_relayed_codex_is_refused_before_anything_is_queued(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _identity = relay_worker(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="nothing was queued"):
        sessions.goal("worker", "finish the brief", ready_timeout=0)
    record = sessions.get("worker")
    assert record.goal is None and record.goal_message_id is None
