"""The one-time orientation and the receipt spelling (owner 358), Python half.

The literals here are the contract: the Rust edition and the cross
differential pin the same bytes, so they're written out whole rather
than assembled from the renderer's own pieces. Interactive starts run
against the fake Herdr client; turn-runner starts capture what the
worker boundary receives, because that boundary owns the numbered
turns a slash brief splits across.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
from typing import cast

import pytest

from agentctl import cli, orientation
from agentctl.client import HerdrClient
from agentctl.sessions import Sessions
from agentctl.subagents import AgentRecord
from .test_herdr_subagents import FakeManagedClient, setup

_NAMED = (
    "You are worker, and you answer to coordinator through agentctl.\n\n"
    "When you stop working on an assignment, open your reply with one of two words. "
    "DONE: means the work is finished and someone can check it. BLOCKED: means you "
    "can't go further, including when you're waiting on a test run, a review or a "
    "decision; say what you're waiting on in the same line. Don't write DONE: for "
    "work that's merely paused, and don't invent other state words. Progress notes "
    "while you're still working need no such line.\n\n"
    "Message other agents with agentctl send, never by typing into their terminal. "
    "Messages to coordinator use --queue-only unless you need proof of delivery in "
    "this turn. Where watch-agents runs, send no completion message: your verdict, "
    "reply, and handoff are the report, with the idle episode as backstop. Still "
    "send for a question, or when no watcher runs. A successful send means the "
    "message arrived, not that anyone acted on it; agentctl adv delivery receipt "
    "NAME ID says where a message ended.\n\n"
    "Run agentctl orientation to read this again."
)

_BLANK = (
    "You are an agent managed through agentctl.\n\n"
    "When you stop working on an assignment, open your reply with one of two words. "
    "DONE: means the work is finished and someone can check it. BLOCKED: means you "
    "can't go further, including when you're waiting on a test run, a review or a "
    "decision; say what you're waiting on in the same line. Don't write DONE: for "
    "work that's merely paused, and don't invent other state words. Progress notes "
    "while you're still working need no such line.\n\n"
    "Message other agents with agentctl send, never by typing into their terminal. "
    "Messages to your manager use --queue-only unless you need proof of delivery in "
    "this turn. Where watch-agents runs, send no completion message: your verdict, "
    "reply, and handoff are the report, with the idle episode as backstop. Still "
    "send for a question, or when no watcher runs. A successful send means the "
    "message arrived, not that anyone acted on it; agentctl adv delivery receipt "
    "NAME ID says where a message ended.\n\n"
    "Run agentctl orientation to read this again."
)


def test_the_default_and_blank_orientations_are_exact() -> None:
    assert orientation.render("worker", "coordinator", ["DONE:", "BLOCKED:"]) == _NAMED
    assert orientation.render(None, None, ["DONE:", "BLOCKED:"]) == _BLANK
    # One name without the other, and no trailing newline anywhere.
    assert orientation.render("worker", None, ["DONE:", "BLOCKED:"]).startswith(
        "You are worker, an agent managed through agentctl.\n\n")
    assert orientation.render(None, "lead", ["DONE:", "BLOCKED:"]).startswith(
        "You are an agent who answers to lead through agentctl.\n\n")
    for text in (_NAMED, _BLANK):
        assert not text.endswith("\n") and text.isascii()


def test_custom_markers_keep_the_template_for_two_and_list_the_rest() -> None:
    assert orientation.render("w", None, ["FINISHED:", "STUCK:"]) == (
        "You are w, an agent managed through agentctl.\n\n"
        "When you stop working on an assignment, open your reply with one of two "
        "words. FINISHED: means the work is finished and someone can check it. "
        "STUCK: means you can't go further, including when you're waiting on a test "
        "run, a review or a decision; say what you're waiting on in the same line. "
        "Don't write FINISHED: for work that's merely paused, and don't invent "
        "other state words. Progress notes while you're still working need no such "
        "line.\n\n"
        "Message other agents with agentctl send, never by typing into their "
        "terminal. Messages to your manager use --queue-only unless you need proof "
        "of delivery in this turn. Where watch-agents runs, send no completion "
        "message: your verdict, reply, and handoff are the report, with the idle "
        "episode as backstop. Still send for a question, or when no watcher runs. "
        "A successful send means the message arrived, not that anyone acted on it; "
        "agentctl adv delivery receipt NAME ID says where a message ended.\n\n"
        "Run agentctl orientation to read this again."
    )
    three = orientation.render("w", None, ["A:", "B:", "C:"])
    assert three.split("\n\n")[1] == (
        "When you stop working on an assignment, open your reply with one of these "
        "exact prefixes: A:, B:, C:. When you're waiting on a test run, a review or "
        "a decision, say what you're waiting on in the same line, and don't use a "
        "finished word for work that's merely paused. Don't invent other state "
        "words. Progress notes while you're still working need no such line."
    )
    assert "one of these exact prefixes: ONLY:." in orientation.render(
        None, None, ["ONLY:"])


def test_the_cloud_paragraph_admits_no_watcher_reads_it() -> None:
    assert orientation.render("cloudy", "lead", ["DONE:", "BLOCKED:"], True) == (
        "You are cloudy, and you answer to lead through agentctl.\n\n"
        "When you stop working on an assignment, open your reply with one of two "
        "words. DONE: means the work is finished and someone can check it. BLOCKED: "
        "means you can't go further, including when you're waiting on a test run, a "
        "review or a decision; say what you're waiting on in the same line. Don't "
        "write DONE: for work that's merely paused, and don't invent other state "
        "words. Progress notes while you're still working need no such line.\n\n"
        "No watcher reads a cloud agent's verdict, so your reply is what a person "
        "reads. Put the verdict word and the whole report in that reply, and don't "
        "assume anyone is notified until they look. Message other agents with "
        "agentctl send where it's available, never by typing into their terminal; "
        "messages to lead use --queue-only unless you need proof of delivery in "
        "this turn. A successful send means the message arrived, not that anyone "
        "acted on it; agentctl adv delivery receipt NAME ID says where a message "
        "ended.\n\n"
        "Run agentctl orientation to read this again."
    )
    assert "messages to your manager use --queue-only" in orientation.render(
        None, None, ["DONE:", "BLOCKED:"], True)


def test_done_markers_come_from_settings_and_fall_back_tolerantly(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    registry.mkdir()
    assert orientation.markers(registry) == ["DONE:", "BLOCKED:"]
    settings = registry / "settings.json"
    for text, expected in (
        ('{"done_markers": ["FINISHED:", "STUCK:"]}', ["FINISHED:", "STUCK:"]),
        ('{"done_markers": ["A:", "B:", "C:"]}', ["A:", "B:", "C:"]),
        ('{"done_markers": ["ONLY:"], "unknown": 1}', ["ONLY:"]),
        ('{"done_markers": []}', ["DONE:", "BLOCKED:"]),
        ('{"done_markers": ["", "B:"]}', ["DONE:", "BLOCKED:"]),
        ('{"done_markers": "DONE:"}', ["DONE:", "BLOCKED:"]),
        ('{"done_markers": [1]}', ["DONE:", "BLOCKED:"]),
        ('{"done_markers": null}', ["DONE:", "BLOCKED:"]),
        ("{}", ["DONE:", "BLOCKED:"]),
        ("[]", ["DONE:", "BLOCKED:"]),
        ("not json", ["DONE:", "BLOCKED:"]),
        # Past the shared 64 KiB settings bound, so unusable whole.
        ('{"done_markers": ["A:"], "pad": "' + "x" * (64 * 1024) + '"}',
         ["DONE:", "BLOCKED:"]),
    ):
        settings.write_text(text, encoding="utf-8")
        assert orientation.markers(registry) == expected, text[:60]
    assert orientation.markers(tmp_path / "absent") == ["DONE:", "BLOCKED:"]


@pytest.mark.parametrize("brief,slash", [
    ("/goal finish the parser", True),
    ("  /compact  ", True),
    ("/a-b:c_d 1", True),
    ("/tmp/build.log is the log", False),
    ("/goal finish\nand then more", False),
    ("/goal\tfinish", False),
    ("/1a", False),
    ("Fix /goal handling", False),
    ("/", False),
])
def test_a_slash_brief_is_one_command_line(brief: str, slash: bool) -> None:
    assert orientation.slash_brief(brief) is slash


def _record(registry: Path, name: str, *, managed_by: dict[str, object] | None = None) -> None:
    directory = registry / "agents" / name
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    for path in (registry, registry / "agents", directory):
        os.chmod(path, 0o700)
    document = AgentRecord(
        name, f"tok-{name}", "codex", str(registry.parent), 1.0,
        lifecycle="running", adapter="herdr",
    ).to_document()
    if managed_by is not None:
        document["managed_by"] = managed_by
    path = directory / "agent.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    os.chmod(path, 0o600)


def _designate(registry: Path, name: str) -> None:
    path = registry / "coordinator.json"
    path.write_text(json.dumps({
        "schema": "agentctl-coordinator/v1", "name": name,
        "token": f"tok-{name}", "set_at": 0,
    }), encoding="utf-8")
    os.chmod(path, 0o600)


def _queue_documents(manager: object, name: str, lane: str) -> list[dict[str, object]]:
    queue = Path(cast(Sessions, manager)._queue(name)) / lane
    return [json.loads(path.read_text(encoding="utf-8"))
            for path in sorted(queue.glob("*.json"))] if queue.exists() else []


def test_a_fresh_interactive_brief_carries_it_once_and_the_purpose_stays_pristine(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    manager, fake = setup(tmp_path, monkeypatch)
    brief = "[from coord via agentctl · reply: agentctl send coord]\nReview the parser change\n"
    result = manager.start("worker", cwd=str(tmp_path), brief=brief)
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    assert fake.submitted == [f"{taught}\n\n{brief}"]
    # Purpose read the caller's brief, never the framing above it.
    assert result["purpose"] == "Review the parser change"
    # The hand-written header lost the first line, so the stamp is explicit.
    processed = _queue_documents(manager, "worker", "processed")
    assert [document["text"] for document in processed] == fake.submitted
    assert processed[0]["sender_agent"] == "coord"
    # A later send teaches nothing again.
    manager.send("worker", "one more thing")
    assert fake.submitted[1:] == ["one more thing"]


def test_a_resumed_or_briefless_interactive_start_gets_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("quiet", cwd=str(tmp_path))
    assert fake.submitted == []
    assert _queue_documents(manager, "quiet", "inbox") == []
    manager.start("worker", cwd=str(tmp_path), resume="old-session-9", brief="carry on")
    assert fake.submitted == ["carry on"]
    assert _queue_documents(manager, "worker", "inbox") == []


def test_a_slash_brief_travels_bare_with_the_orientation_queued_behind_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="/compact")
    assert fake.submitted == ["/compact"]
    inbox = _queue_documents(manager, "worker", "inbox")
    assert [document["text"] for document in inbox] == [
        orientation.render("worker", None, ["DONE:", "BLOCKED:"])]


def test_the_manager_is_the_proved_caller_else_the_designated_coordinator(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _record(manager.registry, "coord")
    _designate(manager.registry, "coord")
    manager.start("worker", cwd=str(tmp_path), brief="first task")
    assert fake.submitted == [
        orientation.render("worker", "coord", ["DONE:", "BLOCKED:"]) + "\n\nfirst task"]
    # A proved sub-coordinator outranks the root, because it's who the
    # lane actually answers to even though this edition records no edge.
    monkeypatch.setattr(manager, "caller_agent", lambda: "lieutenant")
    manager.start("second", cwd=str(tmp_path), brief="next task")
    assert fake.submitted[1] == (
        orientation.render("second", "lieutenant", ["DONE:", "BLOCKED:"]) + "\n\nnext task")


def test_custom_settings_words_reach_a_fresh_brief(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.registry.mkdir(mode=0o700, parents=True)
    (manager.registry / "settings.json").write_text(
        '{"done_markers": ["FINISHED:", "STUCK:"]}', encoding="utf-8")
    manager.start("worker", cwd=str(tmp_path), brief="first task")
    assert fake.submitted == [
        orientation.render("worker", None, ["FINISHED:", "STUCK:"]) + "\n\nfirst task"]


def _turn_runner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[Sessions, list[tuple[str, dict[str, object]]]]:
    calls: list[tuple[str, dict[str, object]]] = []

    def worker(
        _sessions: Sessions, record: AgentRecord, action: str, **options: object,
    ) -> dict[str, object]:
        calls.append((action, dict(options)))
        return {
            "record": {"mode": "headless", "backend": record.backend,
                       "session_id": f"native-{record.name}", "presentation_pane": "w1:headless"},
            "result": {"agents": [{"name": record.name, "status": "idle"}]},
        }

    monkeypatch.setattr(Sessions, "_worker", worker)
    return Sessions(cast(HerdrClient, FakeManagedClient()), tmp_path / "registry"), calls


def test_a_turn_runner_brief_carries_it_and_a_slash_brief_splits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    sessions, calls = _turn_runner(tmp_path, monkeypatch)
    result = sessions.start_session(
        "worker", cwd=str(tmp_path), mode="headless", harness="codex",
        brief="# Review the parser\nDetails follow")
    starts = [options for action, options in calls if action == "start"]
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    assert starts[0]["brief"] == f"{taught}\n\n# Review the parser\nDetails follow"
    assert result["purpose"] == "Review the parser"
    assert [action for action, _ in calls if action == "send"] == []

    sessions.start_session(
        "slashed", cwd=str(tmp_path), mode="headless", harness="codex",
        brief="/goal finish it")
    starts = [options for action, options in calls if action == "start"]
    assert starts[1]["brief"] == "/goal finish it"
    sends = [options for action, options in calls if action == "send"]
    assert sends == [{"text": orientation.render("slashed", None, ["DONE:", "BLOCKED:"]),
                      "model": None}]

    # No brief, no turn: an orientation alone would run work nobody asked for.
    sessions.start_session("quiet", cwd=str(tmp_path), mode="headless", harness="codex")
    starts = [options for action, options in calls if action == "start"]
    assert starts[2]["brief"] is None
    assert len([action for action, _ in calls if action == "send"]) == 1


def test_the_orientation_command_blanks_names_and_writes_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    absent = tmp_path / "absent"
    assert cli.main(["--registry", str(absent), "orientation"]) == 0
    assert capsys.readouterr().out == _BLANK + "\n"
    assert not absent.exists()

    registry = tmp_path / "registry"
    _record(registry, "coord")
    _record(registry, "lieutenant")
    _record(registry, "worker", managed_by={
        "agent": "lieutenant", "token": "tok-lieutenant",
        "registry": os.path.realpath(registry), "proof": "assigned"})
    _designate(registry, "coord")
    (registry / "settings.json").write_text(
        '{"done_markers": ["FINISHED:", "STUCK:"]}', encoding="utf-8")
    before = sorted(path.relative_to(registry).as_posix() for path in registry.rglob("*"))
    monkeypatch.setenv("AGENTCTL_AGENT", "worker")
    assert cli.main(["--registry", str(registry), "orientation"]) == 0
    # The recorded manager, not the root the tree hangs parentless lanes under.
    assert capsys.readouterr().out == orientation.render(
        "worker", "lieutenant", ["FINISHED:", "STUCK:"]) + "\n"
    monkeypatch.setenv("AGENTCTL_AGENT", "lieutenant")
    assert cli.main(["--registry", str(registry), "orientation"]) == 0
    assert capsys.readouterr().out == orientation.render(
        "lieutenant", "coord", ["FINISHED:", "STUCK:"]) + "\n"
    monkeypatch.setenv("AGENTCTL_AGENT", "coord")
    assert cli.main(["--registry", str(registry), "orientation"]) == 0
    # The coordinator answers to nobody here, never to itself.
    assert capsys.readouterr().out == orientation.render(
        "coord", None, ["FINISHED:", "STUCK:"]) + "\n"
    assert sorted(path.relative_to(registry).as_posix()
                  for path in registry.rglob("*")) == before


def test_the_receipt_command_shares_the_status_message_reader(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="first task")
    manager.queue_only("worker", "queued for later", message_id="later-1")
    registry = str(manager.registry)
    outcomes = []
    for arguments in (
        ["--registry", registry, "adv", "delivery", "receipt", "worker", "later-1"],
        ["--registry", registry, "receipt", "worker", "later-1"],
        ["--registry", registry, "status", "worker", "--message", "later-1"],
    ):
        code = cli.main(arguments)
        captured = capsys.readouterr()
        outcomes.append((code, captured.out, captured.err))
    # One document and one exit, however it's spelled.
    assert outcomes[0] == outcomes[1] == outcomes[2]
    assert outcomes[0][0] == 75 and outcomes[0][2] == ""
    document = json.loads(outcomes[0][1])
    assert document["state"] == "pending" and document["agent"] == "worker"
    assert "schema" not in document

    assert cli.main(["--registry", registry, "adv", "delivery", "receipt",
                     "worker", "later-1", "--json"]) == 75
    versioned = json.loads(capsys.readouterr().out)
    assert versioned == {**document, "schema": "agentctl-receipt/v1"}
    assert cli.main(["--registry", registry, "adv", "delivery", "receipt",
                     "worker", "never-sent"]) == 1
    assert json.loads(capsys.readouterr().out)["state"] == "unknown"
    # A send that doesn't end delivered names a receipt that runs.
    sessions = Sessions(cast(HerdrClient, FakeManagedClient()), manager.registry)
    result = sessions.send_session("worker", "parked", message_id="parked-1", queue_only=True)
    # Printed exact commands keep the old spelling, matching Rust.
    assert result["receipt"] == "agentctl receipt worker parked-1"
