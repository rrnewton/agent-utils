"""The one-time orientation and the receipt spelling (owner 358), Python half.

The literals here are the contract: the Rust edition and the cross
differential pin the same bytes, so they're written out whole rather
than assembled from the renderer's own pieces. Interactive starts run
against the fake Herdr client; turn-runner starts capture what the
worker boundary receives, because that boundary owns the numbered
turns a slash brief splits across.
"""
from __future__ import annotations

import hashlib
import json
import os
import time
from collections.abc import Callable
from dataclasses import replace
from pathlib import Path
from typing import cast

import pytest

from agentctl import agent as delivery
from agentctl import cli, orientation
from agentctl.client import AgentPaneInfo, HerdrClient
from agentctl.errors import AgentDeliveryError, AgentPending, AgentRefused
from agentctl.sessions import Sessions
from agentctl.subagents import AgentRecord, ManagedAgents
from .test_agentctl_direct_reports import _grant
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
    assert orientation.markers(registry) == (["DONE:", "BLOCKED:"], None)
    settings = registry / "settings.json"
    for text, expected in (
        ('{"done_markers": ["FINISHED:", "STUCK:"]}', ["FINISHED:", "STUCK:"]),
        ('{"done_markers": ["A:", "B:", "C:"]}', ["A:", "B:", "C:"]),
        ('{"done_markers": ["ONLY:"], "unknown": 1}', ["ONLY:"]),
    ):
        settings.write_text(text, encoding="utf-8")
        assert orientation.markers(registry) == (expected, None), text[:60]
    # Present but unusable: the default whole, with a warning naming
    # the key, so the drift isn't silent. One bad word poisons the
    # set rather than teaching half of it.
    for text in (
        '{"done_markers": []}',
        '{"done_markers": ["", "B:"]}',
        '{"done_markers": "DONE:"}',
        '{"done_markers": [1]}',
        '{"done_markers": ["DONE:", "DONE:"]}',
        '{"done_markers": ["FINISHED:", " STUCK:"]}',
        '{"done_markers": ["*DONE:"]}',
        '{"done_markers": ["DO\\nNE:"]}',
    ):
        settings.write_text(text, encoding="utf-8")
        words, warning = orientation.markers(registry)
        assert words == ["DONE:", "BLOCKED:"], text
        assert warning is not None and "done_markers" in warning, text
        assert "using DONE: and BLOCKED:" in warning, text
    # Absent and damaged stay silent, which is the parity both
    # readers can hold, the oversized file included.
    for text in (
        '{"done_markers": null}',
        "{}",
        "[]",
        "not json",
        '{"done_markers": ["A:"], "pad": "' + "x" * (64 * 1024) + '"}',
    ):
        settings.write_text(text, encoding="utf-8")
        assert orientation.markers(registry) == (["DONE:", "BLOCKED:"], None), text[:60]
    assert orientation.markers(tmp_path / "absent") == (["DONE:", "BLOCKED:"], None)


def test_markers_the_parsers_could_never_match_are_refused_with_a_reason() -> None:
    # The Rust edition pins this same table.
    assert orientation.validate_markers(["DONE:", "BLOCKED:"]) is None
    assert orientation.validate_markers(["ONLY:"]) is None
    assert orientation.validate_markers(["BLOCKED", "BLOCKED:"]) is None  # a prefix matches
    assert orientation.validate_markers(["X" * 64]) is None
    assert orientation.validate_markers([f"M{n}:" for n in range(16)]) is None
    for bad in (
        [], [f"M{n}:" for n in range(17)], [""], ["X" * 65],
        ["\u00e9" * 33],  # 64 bytes is bytes, not characters
        ["DONE:", "DONE:"], [" ", "DONE:"], [" DONE:"], ["DONE: "],
        ["\u00a0DONE:"], ["DONE:\u00a0"], ["DO\nNE:"], ["DO\tNE:"],
        ["DONE:\x1b"], ["DONE:\u202e"], ["DONE:\u2066"],
        # Typed as a line feed, then the default-ignorables a screen
        # may render away, and the interlinear-annotation format
        # characters Unicode leaves out of that set.
        ["DO\u2028NE:"], ["DO\u2029NE:"], ["DO\u200bNE:"],
        ["DONE:\ufeff"], ["DONE:\ufe0f"], ["DONE:\u00ad"], ["DONE:\U000e0041"],
        ["DO\ufff9NE:"], ["DO\ufffaNE:"], ["DO\ufffbNE:"],
        ["*DONE:"], ["_DONE:"], ["#DONE:"],
        ["\u25c6DONE:"], ["\u25cfDONE:"], ["\u23faDONE:"], ["\u2022DONE:"],
    ):
        assert orientation.validate_markers(bad) is not None, bad
    assert orientation.validate_markers(["DO\ufff9NE:"]) == (
        "marker 1 holds a control, direction, line-separator, "
        "default-ignorable or interlinear-annotation character")


@pytest.mark.parametrize("brief,slash", [
    # The Rust edition pins this same table. Its trim() set is the
    # contract, so \x1c stays where Python's strip() would eat it and
    # a non-breaking space goes.
    ("/goal fix the parser", True),
    ("/goal\tfix the parser", True),
    ("/compact", True),
    ("/compact\n", True),
    ("  /goal fix it", True),
    ("\t/goal fix it", True),
    ("\u00a0/goal fix it", True),
    ("/goal fix it\nand then ship it", False),
    ("/goal fix it\r\nmore", False),
    ("\x1c/goal fix it", False),
    ("/tmp/build.log shows it", False),
    ("fix /goal later", False),
    ("", False),
    ("/", False),
    ("/a-b:c_d 1", True),
    ("/1a", False),
])
def test_a_slash_brief_is_one_command_line(brief: str, slash: bool) -> None:
    assert orientation.slash_brief(brief) is slash


def _record(
    registry: Path, name: str, *, managed_by: dict[str, object] | None = None,
    lifecycle: str = "running", adapter: str = "herdr", backend: str = "herdr",
    mode: str = "interactive", created_at: float = 1.0, directory: Path | None = None,
    identity: object | None = None, extra: dict[str, object] | None = None,
) -> None:
    directory = directory or registry / "agents" / name
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    for path in (registry, registry / "agents", directory):
        if path.exists():
            os.chmod(path, 0o700)
    record = AgentRecord(
        name, f"tok-{name}", "codex", str(registry.parent), created_at,
        lifecycle=lifecycle, adapter=adapter, backend=backend, mode=mode,
    )
    if identity is not None:
        record.harness_identity = identity  # type: ignore[assignment]
    document = record.to_document()
    if managed_by is not None:
        document["managed_by"] = managed_by
    if extra:
        document.update(extra)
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


def test_a_raw_resume_selector_gets_no_orientation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Owner 358 review: `resume ID` without --resume is allowed, and
    # it launches the old conversation, so a brief mustn't reteach it.
    from agentctl.profiles import raw_resume_selector

    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path),
                  harness_args=("resume", "raw-conversation"), brief="carry on")
    assert fake.submitted == ["carry on"]
    assert _queue_documents(manager, "worker", "inbox") == []
    for harness, argv, resumes in [
        ("codex", ["resume", "x"], True), ("muse", ["resume", "x"], True),
        ("claude", ["--resume=x"], True), ("claude", ["-c"], True),
        ("claude", ["--session-id=x"], False),
        ("agy", ["--conversation=x"], True), ("agy", ["--continue"], True),
        ("pi", ["--session=x"], True), ("pi", ["--fork=x"], True),
        ("pi", ["--no-session"], False), ("codex", ["--yolo"], False),
        ("muse", ["--resume"], False),
    ]:
        assert raw_resume_selector(harness, argv) is resumes, (harness, argv)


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
    # The teaching rides the same start RPC, so there's one failure
    # point and no live worker for a follow-up failure to strand.
    assert starts[1]["follow_up"] == orientation.render(
        "slashed", None, ["DONE:", "BLOCKED:"])
    assert starts[0]["follow_up"] is None
    assert [action for action, _ in calls if action == "send"] == []

    # No brief, no turn: an orientation alone would run work nobody asked for.
    sessions.start_session("quiet", cwd=str(tmp_path), mode="headless", harness="codex")
    starts = [options for action, options in calls if action == "start"]
    assert starts[2]["brief"] is None and starts[2]["follow_up"] is None
    assert [action for action, _ in calls if action == "send"] == []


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
    _record(registry, "lieutenant", extra=_grant(registry))
    _record(registry, "worker", managed_by={
        "agent": "lieutenant", "token": "tok-lieutenant",
        "registry": os.path.realpath(registry), "proof": "assigned"})
    _designate(registry, "coord")
    (registry / "settings.json").write_text(
        '{"done_markers": ["FINISHED:", "STUCK:"]}', encoding="utf-8")
    before = sorted(path.relative_to(registry).as_posix() for path in registry.rglob("*"))
    monkeypatch.setenv("AGENTCTL_AGENT", "worker")
    assert cli.main(["--registry", str(registry), "orientation"]) == 0
    # The granted manager the effective tree reaches, not the root
    # it hangs parentless lanes under; an ungranted edge rolls up.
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


_WORKING = "• Working (2s • esc to interrupt)\n› Ask Codex to do anything\n  GPT · /work"
_DIALOG = ("Replace goal?\nNew objective: another task\n"
           "› 1. Replace current goal  Set the new objective and start it now\n"
           "2. Cancel  Keep the current goal\nPress enter to confirm or esc to go back")


def _pane(fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch, status: str,
          screen: str = _WORKING, pane: str = "w1:p1") -> None:
    fake.infos[pane] = replace(fake.infos[pane], status=status)
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)


def _working_after_launch(fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch) -> None:
    """A harness that launches straight into a working pane."""
    original = fake.start_agent

    def start_agent(name: str, kind: str, pane_id: str, arguments: tuple[str, ...],
                    *, timeout: float) -> None:
        original(name, kind, pane_id, arguments, timeout=timeout)
        fake.infos[pane_id] = replace(fake.infos[pane_id], status="working")

    monkeypatch.setattr(fake, "start_agent", start_agent)
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: _WORKING)


def _queue_path(manager: object, name: str, lane: str, identifier: str) -> Path:
    return Path(cast(Sessions, manager)._queue(name)) / lane / f"{identifier}.json"


def _edit(path: Path, **fields: object) -> None:
    document = json.loads(path.read_text(encoding="utf-8"))
    document.update(fields)
    path.write_text(json.dumps(document), encoding="utf-8")


def test_a_slash_brief_left_pending_keeps_its_teaching_and_types_first(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The pane won't take a slash, which is the case an always-ready
    # fake can't see: the start still fails pending, but both items
    # stand durable and no later drain can type the teaching first.
    monkeypatch.setenv("AGENTCTL_AGENT", "coord")
    manager, fake = setup(tmp_path, monkeypatch)
    _working_after_launch(fake, monkeypatch)
    with pytest.raises(AgentPending):
        manager.start("worker", cwd=str(tmp_path), brief="/goal finish it", ready_timeout=0)
    inbox = {str(document["id"]): document
             for document in _queue_documents(manager, "worker", "inbox")}
    assert len(inbox) == 2 and fake.submitted == []
    brief_id = next(key for key in inbox if key.startswith("brief-"))
    taught_id = next(key for key in inbox if key.startswith("orientation-"))
    # Known before either write, from this generation's token.
    token = manager.get("worker").token
    suffix = delivery.token_marker(token).removeprefix("sha256:")
    assert (brief_id, taught_id) == (f"brief-{suffix}", f"orientation-{suffix}")
    assert inbox[brief_id]["text"] == "/goal finish it"
    assert inbox[taught_id]["delivery_order"] == {"kind": "after", "id": brief_id}
    # The lesson isn't work and the bare slash brief stays a brief,
    # so each item of the pair says what it is on its own.
    assert inbox[taught_id]["send_kind"] == "orientation"
    assert inbox[brief_id]["send_kind"] == "brief"
    # Agentctl's own words don't borrow the shell that ran the start.
    assert "sender_agent" not in inbox[taught_id]
    assert inbox[brief_id]["sender_agent"] == "coord"

    held, code = manager.receipt("worker", taught_id)
    assert code == 75 and held["state"] == "held" and held["deadline"] is None
    assert held["reason"] == f"held by delivery order: {taught_id} waits for prompt {brief_id}"
    assert manager.receipt("worker", brief_id)[0]["state"] == "pending"

    # Ordinary work still passes a slash a working pane holds (#3180);
    # only the slash's own orientation can't, and it doesn't swell
    # the count status reports either.
    manager.queue_only("worker", "meanwhile, check the logs", message_id="followup-1")
    block = manager.status("worker")["head_of_line_block"]
    assert isinstance(block, dict) and block["ordinary_behind"] == 1
    drained = manager.drain("worker", ready_timeout=30.0)
    assert drained.delivered == ("followup-1",)
    assert fake.submitted == ["meanwhile, check the logs"]
    assert drained.blocked is not None and "held by delivery order" in drained.blocked

    _pane(fake, monkeypatch, "idle")
    assert manager.drain("worker").delivered == (brief_id, taught_id)
    assert fake.submitted[1:] == [
        "/goal finish it", orientation.render("worker", None, ["DONE:", "BLOCKED:"])]


def test_a_tab_goal_travels_bare(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="/goal\tfix the parser")
    assert fake.submitted == ["/goal\tfix the parser"]
    inbox = _queue_documents(manager, "worker", "inbox")
    assert len(inbox) == 1 and inbox[0]["delivery_order"]["kind"] == "after"  # type: ignore[index]


def _queue_ordered(manager: object, name: str, identifier: str, text: str,
                   order: delivery.DeliveryOrder | None = None) -> None:
    queue = cast(Sessions, manager)._queue(name)
    delivery.enqueue(queue, text, message_id=identifier, delivery_order=order,
                     no_derived_sender=order is not None)


def test_a_carried_barrier_holds_older_work_and_survives_a_dialog(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # What a Rust fresh revive leaves beside a carried queue: the
    # teaching is newer than everything it has to precede, and the
    # pane sits at a dialog. Timestamps alone would type it last.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    now = time.time()
    chat = "chat-" + "a" * 64
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _queue_ordered(manager, "worker", chat, "an owner request")
    _queue_ordered(manager, "worker", "notice-1", "the conversation is fresh",
                   delivery.DeliveryBarrier(1))
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    _edit(_queue_path(manager, "worker", "inbox", "old-1"), queued_at=now - 3600)
    _edit(_queue_path(manager, "worker", "inbox", chat), queued_at=now - 3500)
    _edit(_queue_path(manager, "worker", "inbox", "teach-1"), queued_at=now - 60)
    _edit(_queue_path(manager, "worker", "inbox", "notice-1"), queued_at=now - 50)

    held, code = manager.receipt("worker", "old-1")
    assert code == 75 and held["state"] == "held"
    assert held["reason"] == (
        "held by delivery order: old-1 waits for barrier prompt teach-1 (sequence 0)")
    assert manager.receipt("worker", "teach-1")[0]["state"] == "pending"

    _pane(fake, monkeypatch, "blocked", _DIALOG)
    for _ in range(delivery.BLOCKED_PASS_BOUND + 1):
        drained = manager.drain("worker", ready_timeout=0)
        assert drained.delivered == () and fake.submitted == []
        # The drain stopped at the barrier and still names the gate.
        assert drained.blocked is not None and "held by delivery order" in drained.blocked
    # Settled dialog passes file nothing here, and expiry took nothing.
    assert sorted(str(document["id"]) for document in _queue_documents(manager, "worker", "inbox")) \
        == sorted(["old-1", chat, "notice-1", "teach-1"])
    teach = json.loads(_queue_path(manager, "worker", "inbox", "teach-1").read_text())
    assert "blocked_passes" not in teach and teach["blocked_reason"] == "dialog_open"

    _pane(fake, monkeypatch, "idle")
    assert manager.drain("worker").delivered == ("teach-1", "notice-1", "old-1", chat)
    assert fake.submitted == [
        "the teaching", "the conversation is fresh", "carried work", "an owner request"]


def test_the_claim_gate_holds_work_a_barrier_arrived_behind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Selection is only a snapshot: the delivery lock drops during
    # the readiness wait, so a barrier that arrives there still has
    # to win at claim time.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    arrived: list[bool] = []

    def read(*_args: object, **_kwargs: object) -> str:
        if not arrived:
            arrived.append(True)
            _queue_ordered(manager, "worker", "teach-1", "the teaching",
                           delivery.DeliveryBarrier(0))
        return _WORKING

    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    monkeypatch.setattr(fake, "read", read)
    drained = manager.drain("worker", ready_timeout=30.0)
    assert drained.delivered == () and fake.submitted == []
    assert drained.blocked == (
        "held by delivery order: old-1 waits for barrier prompt teach-1 (sequence 0)")
    assert manager.drain("worker", ready_timeout=30.0).delivered == ("teach-1", "old-1")
    assert fake.submitted == ["the teaching", "carried work"]


def test_a_malformed_order_files_invalid_at_its_turn(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "bad-1", "hand edited")
    _queue_ordered(manager, "worker", "later-1", "work behind it")
    _edit(_queue_path(manager, "worker", "inbox", "bad-1"),
          delivery_order={"kind": "barrier", "sequence": "0"})
    held, _code = manager.receipt("worker", "later-1")
    assert held["state"] == "held" and "malformed" in str(held["reason"])
    assert manager.receipt("worker", "bad-1")[0]["state"] == "held"

    drained = manager.drain("worker")
    # The invalid filing keeps holding the queue: the teaching is still
    # the teaching however its order was written.
    assert drained.quarantined == ("bad-1",) and drained.delivered == ()
    assert fake.submitted == []
    assert drained.blocked is not None and "filed failed" in drained.blocked
    failed, code = manager.receipt("worker", "bad-1")
    assert code == 76 and failed["state"] == "failed"
    assert "invalid delivery_order" in str(failed["reason"])
    assert failed["reached_target"] == "proven_not"
    # The gate's words classify as other, never as a busy pane.
    assert delivery.classify_blocked(str(held["reason"])) == "other"
    # The release an operator's cancel records on the filing ends the hold.
    _edit(_queue_path(manager, "worker", "failed", "bad-1"),
          delivery_order_released_at=time.time(),
          delivery_order_release_reason="hand edit, not wanted")
    assert manager.drain("worker").delivered == ("later-1",)
    assert fake.submitted == ["work behind it"]


def test_delivery_order_shapes_and_releases(tmp_path: Path) -> None:
    # The queue crate pins these same shapes, in these same words.
    def parsed(order: object) -> object:
        return delivery._parsed_delivery_order({"id": "teach-1", "delivery_order": order})

    assert parsed({"kind": "barrier", "sequence": 0}) == (delivery.DeliveryBarrier(0), None)
    assert parsed({"kind": "after", "id": "brief-1"}) == (delivery.DeliveryAfter("brief-1"), None)
    assert delivery._parsed_delivery_order({"id": "x"}) == (None, None)
    for bad in (None, "barrier", {"kind": "first"}, {"sequence": 0}, {"kind": "barrier"},
                {"kind": "barrier", "sequence": 0, "id": "x"},
                {"kind": "barrier", "sequence": 0.5}, {"kind": "barrier", "sequence": -1},
                {"kind": "barrier", "sequence": 2**32}, {"kind": "barrier", "sequence": True},
                {"kind": "after"}, {"kind": "after", "id": "a/b"}, {"kind": "after", "id": ""},
                {"kind": "after", "id": 7}, {"kind": "after", "id": "brief-1", "sequence": 0},
                {"kind": "after", "id": "teach-1"}):
        assert parsed(bad)[1] is not None, bad  # type: ignore[index]
    with pytest.raises(AgentDeliveryError, match="queued message bad-1"):
        delivery.enqueue(str(tmp_path / "q"), "teaching", message_id="bad-1",
                         delivery_order=delivery.DeliveryAfter("bad-1"))

    # A missing dependency releases its dependent, an inflight barrier
    # holds everything, and a cycle holds every member visibly.
    queue = str(tmp_path / "q")
    delivery.enqueue(queue, "teaching", message_id="teach-1",
                     delivery_order=delivery.DeliveryAfter("gone-1"))
    assert delivery._delivery_order_hold(queue, "teach-1", delivery._load(
        str(tmp_path / "q" / "inbox" / "teach-1.json"))) is None
    delivery.enqueue(queue, "barrier", message_id="bar-1",
                     delivery_order=delivery.DeliveryBarrier(0))
    os.replace(tmp_path / "q" / "inbox" / "bar-1.json",
               tmp_path / "q" / "inflight" / "bar-1.json")
    hold = delivery._delivery_order_hold(queue, "teach-1", delivery._load(
        str(tmp_path / "q" / "inbox" / "teach-1.json")))
    assert hold == ("held by delivery order: teach-1 waits for barrier prompt bar-1 (sequence 0)", "waits")
    # The cycle itself, and a self-dependency judged by file name.
    cycle = str(tmp_path / "cycle")
    delivery.enqueue(cycle, "a", message_id="a-1", delivery_order=delivery.DeliveryAfter("b-1"))
    delivery.enqueue(cycle, "b", message_id="b-1", delivery_order=delivery.DeliveryAfter("a-1"))
    delivery.enqueue(cycle, "free", message_id="free-1")
    for identifier in ("a-1", "b-1"):
        hold = delivery._delivery_order_hold(cycle, identifier, delivery._load(
            str(tmp_path / "cycle" / "inbox" / f"{identifier}.json")))
        assert hold is not None and "held by delivery order" in hold[0] and hold[1] == "waits"
    assert delivery._delivery_order_hold(cycle, "free-1", delivery._load(
        str(tmp_path / "cycle" / "inbox" / "free-1.json"))) is None
    assert delivery._parsed_delivery_order(
        {"id": "other", "delivery_order": {"kind": "after", "id": "teach-1"}},
        "teach-1")[1] is not None
    # Pacing passes ordering work, and owner standing survives framing.
    assert delivery._pacing_due(
        "teach-1", {"delivery_order": {"kind": "barrier", "sequence": 0},
                    "pacing_tier": "status", "queued_at": 0.0},
        [{"confirmed_at": 100.0}], 100.0)
    assert delivery._is_owner_prompt(
        "brief-1", {"text": "You are w.\n\n[from human@x]", "sender_agent": "human@x"})
    assert not delivery._is_owner_prompt(
        "brief-1", {"text": "work", "sender_agent": "human@x", "raw_slash": {}})
    # The pending bound takes ordinary work past it and never the
    # teaching, though a writer's own not_after still ends an item.
    aged = tmp_path / "aged"
    delivery.enqueue(str(aged), "old", message_id="old-1")
    delivery.enqueue(str(aged), "teaching", message_id="teach-1",
                     delivery_order=delivery.DeliveryBarrier(0))
    delivery.enqueue(str(aged), "bounded", message_id="bounded-1",
                     delivery_order=delivery.DeliveryBarrier(1))
    for identifier in ("old-1", "teach-1", "bounded-1"):
        _edit(aged / "inbox" / f"{identifier}.json", queued_at=0.0)
    _edit(aged / "inbox" / "bounded-1.json", not_after=1000)
    # Work a barrier holds doesn't expire either; only a writer's own
    # not_after ends anything here.
    assert delivery.expire_pending(str(aged), 3600.0, 100000.0) == ["bounded-1"]
    assert (aged / "inbox" / "old-1.json").exists()
    assert (aged / "inbox" / "teach-1.json").exists()
    # A requeue copies the whole document into the ordinary lane.
    os.replace(aged / "inbox" / "teach-1.json", aged / "failed" / "teach-1.json")
    delivery.requeue_failed_id(str(aged), "teach-1", str(aged / "failed" / "teach-1.json"))
    assert json.loads((aged / "inbox" / "teach-1.json").read_text())["delivery_order"] == {
        "kind": "barrier", "sequence": 0}


def test_internal_items_each_name_a_kind_before_anything_writes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("AGENTCTL_AGENT", "coord")
    # There's no default to inherit by silence.
    with pytest.raises(TypeError):
        delivery.InternalQueueItem("teach-1", "the teaching")  # type: ignore[call-arg]
    queue = tmp_path / "q"
    pair = (
        delivery.InternalQueueItem(
            "teach-1", "the teaching", send_kind="orientation",
            delivery_order=delivery.DeliveryAfter("brief-1"),
            no_derived_sender=True),
        delivery.InternalQueueItem("brief-1", "/goal finish it", send_kind="brief"),
    )
    # An unknown kind on either item leaves no queue at all, rather
    # than half a pair standing beside a refusal.
    for bad in (replace(pair[0], send_kind="cloud"), replace(pair[1], send_kind="")):
        items = (bad, pair[1]) if bad.id == "teach-1" else (pair[0], bad)
        with pytest.raises(AgentDeliveryError, match="unknown send_kind"):
            delivery.queue_internal_items(
                str(queue), delivery.Target(pane_id="w1:p1"), items)
        assert not queue.exists()
    assert delivery.queue_internal_items(
        str(queue), delivery.Target(pane_id="w1:p1"), pair) == [True, True]
    stored = {identifier: json.loads((queue / "inbox" / f"{identifier}.json").read_text())
              for identifier in ("teach-1", "brief-1")}
    assert stored["teach-1"]["send_kind"] == "orientation"
    assert stored["teach-1"]["delivery_order"] == {"kind": "after", "id": "brief-1"}
    assert "sender_agent" not in stored["teach-1"]
    assert stored["brief-1"]["send_kind"] == "brief"
    # The public enqueue forwards its order and sender choice too,
    # instead of dropping them on the way to the classified path.
    plain = tmp_path / "plain"
    delivery.enqueue(str(plain), "ordered", message_id="ordered-1",
                     delivery_order=delivery.DeliveryBarrier(0),
                     no_derived_sender=True)
    ordered = json.loads((plain / "inbox" / "ordered-1.json").read_text())
    assert ordered["send_kind"] == "ordinary"
    assert ordered["delivery_order"] == {"kind": "barrier", "sequence": 0}
    assert "sender_agent" not in ordered


def _edge(registry: Path, parent: str) -> dict[str, object]:
    return {"agent": parent, "token": f"tok-{parent}",
            "registry": os.path.realpath(registry), "proof": "assigned"}


def test_the_manager_walk_sees_every_record_and_names_someone_reachable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    # Our coordinators run headless, so this is the common case, not
    # an edge: the old scan dropped the record whole.
    _record(registry, "coord", adapter="harness-wrapper", mode="headless", backend="none")
    _designate(registry, "coord")
    _record(registry, "lieutenant", lifecycle="launch_failed", managed_by=_edge(registry, "coord"))
    _record(registry, "worker", managed_by=_edge(registry, "lieutenant"))
    monkeypatch.setenv("AGENTCTL_AGENT", "worker")
    assert manager.orientation_text() == orientation.render(
        "worker", "coord", ["DONE:", "BLOCKED:"])
    # A cycle of unreachable lanes ends the walk at the coordinator.
    _record(registry, "loopy", lifecycle="launch_failed", managed_by=_edge(registry, "spiral"))
    _record(registry, "spiral", lifecycle="launch_failed", managed_by=_edge(registry, "loopy"))
    monkeypatch.setenv("AGENTCTL_AGENT", "spiral")
    assert "you answer to coord" in manager.orientation_text()
    # The cloud paragraph is live now that a cloud record can be seen.
    _record(registry, "cloudy", adapter="agentcloud", backend="none",
            managed_by=_edge(registry, "coord"))
    monkeypatch.setenv("AGENTCTL_AGENT", "cloudy")
    assert manager.orientation_text() == orientation.render(
        "cloudy", "coord", ["DONE:", "BLOCKED:"], True)
    # A dead coordinator yields nobody rather than an unreachable name,
    # while a proved caller stays unfiltered whatever its record says.
    _record(registry, "coord", lifecycle="stopped", adapter="harness-wrapper",
            mode="headless", backend="none")
    monkeypatch.setenv("AGENTCTL_AGENT", "worker")
    assert manager.orientation_text() == orientation.render(
        "worker", None, ["DONE:", "BLOCKED:"])
    assert "you answer to" not in manager._start_orientation("fresh")
    monkeypatch.setattr(manager, "caller_agent", lambda: "coord")
    assert "you answer to coord" in manager._start_orientation("fresh")


def test_a_wrapper_caller_is_proved_by_ancestry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import sender_header
    from agentctl.client import CustomProcessIdentity

    manager, _fake = setup(tmp_path, monkeypatch)
    monkeypatch.setattr(sender_header, "boot_id", lambda: "11111111-2222-3333-4444-555555555555")
    identity = CustomProcessIdentity(
        version=1, boot_id="11111111-2222-3333-4444-555555555555", pid=4242, starttime_ticks=99,
        executable_device=1, executable_inode=2)
    _record(manager.registry, "coord", adapter="harness-wrapper", mode="headless",
            backend="none", identity=identity)
    assert manager._agent_for_links([(4242, 99)]) == "coord"
    # Two records at the nearest depth prove nobody, as they do in Rust.
    _record(manager.registry, "other", identity=identity)
    assert manager._agent_for_links([(4242, 99)]) is None


def test_receipts_refuse_what_they_cannot_read_and_hold_what_a_journal_holds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "wrapper", adapter="harness-wrapper", mode="headless", backend="none")
    _record(registry, "cloudy", adapter="agentcloud", backend="none")
    _record(registry, "runner", adapter="turn-runner", mode="headless", backend="tmux")
    for name in ("wrapper", "cloudy"):
        with pytest.raises(AgentRefused, match="Rust agentctl") as refused:
            manager.receipt(name, "any-1")
        assert refused.value.exit_code == 1
    with pytest.raises(AgentRefused, match="numbered and carry no message id"):
        manager.receipt("runner", "any-1")
    # Tmux holds a queue directory, so it answers normally.
    _record(registry, "tmuxy", adapter="tmux", backend="tmux")
    delivery.enqueue(str(registry / "agents" / "tmuxy" / "queue"), "work", message_id="w-1")
    assert manager.receipt("tmuxy", "w-1")[0]["state"] == "pending"

    # The newest archived generation is the one judged.
    archive = registry / "archive"
    _record(registry, "gone", created_at=1.0, directory=archive / "gone-old")
    delivery.enqueue(str(archive / "gone-old" / "queue"), "old", message_id="w-1")
    _record(registry, "gone", created_at=2.0, directory=archive / "gone-new",
            adapter="harness-wrapper", mode="headless", backend="none")
    with pytest.raises(AgentRefused, match="harness-wrapper"):
        manager.receipt("gone", "w-1")

    # An incomplete rename holds a queued prompt, journal first even
    # where a delivery order also holds it, and a record the rename
    # left mid-rewrite isn't needed to say so.
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    record = manager.get("worker")
    manager._write_rename_journal({
        "schema": "agentctl-rename/v1", "token": record.token, "old": "worker",
        "new": "reviewer", "adapter": record.adapter, "pane_id": record.pane_id,
        "tab_id": record.tab_id, "terminal_id": record.terminal_id,
        "workspace_id": record.workspace_id, "journal_id": "0" * 32,
        "started_at": time.time(),
    })
    held, code = manager.receipt("worker", "old-1")
    assert code == 75 and held["state"] == "held"
    # The journal comes first, since an unsure generation is the
    # larger fact, and the order stands beside it rather than being
    # erased by it.
    assert held["reason"] == (
        "rename of 'worker' to 'reviewer' is incomplete; rerun "
        "`agentctl rename worker reviewer`; held by delivery order: old-1 waits "
        "for barrier prompt teach-1 (sequence 0)")
    # Ordinary work the barrier holds is exempt from the pending
    # bound too, so the journal hold must not promise it that ending.
    assert held["deadline"] is None
    assert held["resend"] == (
        "no: it is held untyped until that completes, and the pending bound "
        "won't set it aside; a drain then types it when its delivery order "
        "allows; the reason names what has to change first")
    # The barrier head itself keeps the plainer sentence, since no
    # gate holds it.
    barrier, _code = manager.receipt("worker", "teach-1")
    assert barrier["state"] == "held" and barrier["deadline"] is None
    assert "rename of 'worker' to 'reviewer' is incomplete" in str(barrier["reason"])
    assert barrier["resend"] == (
        "no: it is held untyped until that completes, and the pending bound "
        "won't set it aside; a drain then delivers it under its delivery order")
    (registry / "agents" / "worker" / "agent.json").write_text("{", encoding="utf-8")
    assert manager.receipt("worker", "old-1")[0]["state"] == "held"

    # An archived held copy keeps its reason and drops the live
    # promise: nothing settles an archived queue.
    _record(registry, "stopped", created_at=3.0, directory=archive / "stopped-1")
    queue = str(archive / "stopped-1" / "queue")
    delivery.enqueue(queue, "/compact", message_id="brief-1")
    delivery.enqueue(queue, "the teaching", message_id="teach-1",
                     delivery_order=delivery.DeliveryAfter("brief-1"))
    archived, code = manager.receipt("stopped", "teach-1")
    assert code == 75 and archived["state"] == "held" and archived["archived"] is True
    assert "held by delivery order" in str(archived["reason"])
    assert archived["resend"] == (
        "yes, if still wanted: the recipient was archived while a delivery "
        "order held this copy, so no live drain will settle that order or type it")


def test_an_archived_receipt_offers_no_cancel_recheck_or_deadline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The Rust edition pins these same words. Only pending and held
    # advice used to be rewritten, so a filed barrier in an archived
    # queue still offered the Rust cancel and a same-id recheck
    # against an agent that no longer exists, and an in-flight copy
    # claimed a drain was typing it now.
    manager, _fake = setup(tmp_path, monkeypatch)
    archive = manager.registry / "archive"
    _record(manager.registry, "stopped", created_at=3.0, directory=archive / "stopped-1")
    queue = archive / "stopped-1" / "queue"

    def put(lane: str, identifier: str, **fields: object) -> None:
        (queue / lane).mkdir(mode=0o700, parents=True, exist_ok=True)
        document: dict[str, object] = {
            "id": identifier, "text": "work", "queued_at": 1_700_000_000.0}
        document.update(fields)
        (queue / lane / f"{identifier}.json").write_text(
            json.dumps(document), encoding="utf-8")

    put("inbox", "plain-1", not_after=1_800_000_000_000)
    pending, _code = manager.receipt("stopped", "plain-1")
    assert pending["state"] == "pending" and pending["deadline"] is None
    put("inflight", "barrier-1", delivery_order={"kind": "barrier", "sequence": 0})
    put("inflight", "typing-1")
    put("failed", "teach-1", delivery_order={"kind": "barrier", "sequence": 0},
        delivery_error="possibly submitted", reached_target="unproven")
    put("failed", "never-1", delivery_error="blocked", reached_target="proven_not")
    put("failed", "there-1", delivery_error="misroute", reached_target="proven")
    put("failed", "bare-1", delivery_error="old filing")
    put("cancelled", "aside-1", cancel_reason="expired", cancel_detail="too old")

    for identifier in ("barrier-1", "typing-1"):
        inflight, code = manager.receipt("stopped", identifier)
        assert code == 75 and inflight["deadline"] is None, inflight
        assert inflight["resend"] == (
            "not yet: the recipient was archived while this copy was in "
            "flight, so no live drain will settle it and whether it typed "
            "is unknown; inspect the archived record before sending it again")
    failed, code = manager.receipt("stopped", "teach-1")
    assert code == 76 and failed["state"] == "failed"
    assert failed["resend"] == (
        "not yet: whether it reached the target pane is unproven, and the "
        "recipient was archived, so no cancel or same-id recheck can run "
        "against it; inspect the archived record before sending it again")
    assert manager.receipt("stopped", "never-1")[0]["resend"] == (
        "yes, if still wanted, to a live agent: it never reached the target "
        "pane, and the recipient was archived, so there's no queue left to "
        "cancel or recheck against")
    assert manager.receipt("stopped", "there-1")[0]["resend"] == (
        "no: it reached the target pane before the recipient was archived, "
        "so sending it again would duplicate it")
    assert manager.receipt("stopped", "bare-1")[0]["resend"] == (
        "not yet: this filing records no reach verdict, and the recipient "
        "was archived, so no cancel or same-id recheck can run against it; "
        "inspect the archived record before sending it again")
    assert manager.receipt("stopped", "aside-1")[0]["resend"] == (
        "yes, if still wanted, to a live agent: the recipient was archived "
        "and this copy was set aside untyped")
    # The reason gets archived words too, not only the resend: the
    # gate string for work behind the failed barrier used to offer
    # the cancel verb and a same-id recheck against an agent that no
    # longer exists. The in-flight barrier outranks the failed one,
    # so it goes first, and a malformed order outranks both.
    os.unlink(queue / "inflight" / "barrier-1.json")
    held, _code = manager.receipt("stopped", "plain-1")
    assert held["state"] == "held" and held["deadline"] is None
    assert held["reason"] == (
        "held by delivery order: plain-1 waits for barrier prompt teach-1 "
        "(sequence 0), which is filed failed and held the queue when the "
        "recipient was archived")
    put("inbox", "bad-1", delivery_order={"kind": "barrier"})
    bad, _code = manager.receipt("stopped", "bad-1")
    assert bad["state"] == "held"
    assert bad["reason"] == (
        "held by delivery order: bad-1 carries a malformed delivery_order "
        "(delivery_order barrier must carry exactly kind and sequence), and no "
        "live drain will file it invalid or type what it holds")
    assert manager.receipt("stopped", "plain-1")[0]["reason"] == (
        "held by delivery order: plain-1 waits for prompt bad-1, whose "
        "delivery_order is malformed")
    # A live in-flight barrier keeps its exemption too, while
    # ordinary in-flight work keeps the deadline it always had.
    live = str(tmp_path / "live-queue")
    delivery.enqueue(live, "work", message_id="typing-1")
    delivery.enqueue(live, "the teaching", message_id="teach-1",
                     delivery_order=delivery.DeliveryBarrier(0))
    (Path(live) / "inflight").mkdir(mode=0o700, exist_ok=True)
    for identifier in ("typing-1", "teach-1"):
        os.replace(Path(live) / "inbox" / f"{identifier}.json",
                   Path(live) / "inflight" / f"{identifier}.json")
    assert delivery.receipt_document(live, "teach-1")[0]["deadline"] is None
    assert isinstance(delivery.receipt_document(live, "typing-1")[0]["deadline"], float)
    # Claiming stamped work doesn't bring the bound back: the claim
    # keeps the stamp, expiry honours it, and this reader was the
    # only one that forgot. A writer's own not_after still shows.
    delivery.enqueue(live, "carried", message_id="stamped-1")
    _edit(Path(live) / "inbox" / "stamped-1.json", queued_at=1_700_000_000.0,
          delivery_order_held_at=1_700_000_100.0)
    assert delivery.receipt_document(live, "stamped-1")[0]["deadline"] is None
    os.replace(Path(live) / "inbox" / "stamped-1.json",
               Path(live) / "inflight" / "stamped-1.json")
    assert delivery.receipt_document(live, "stamped-1")[0]["deadline"] is None
    _edit(Path(live) / "inflight" / "stamped-1.json", not_after=1_800_000_000_000)
    assert delivery.receipt_document(live, "stamped-1")[0]["deadline"] == 1_800_000_000.0


def test_a_near_limit_brief_refuses_before_the_record_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # New in this edition, for parity: its enqueue never had a typed
    # limit, so it used to queue a prompt a Rust drain later refused.
    manager, fake = setup(tmp_path, monkeypatch)
    limit = delivery.MAX_TYPED_PROMPT_BYTES
    brief = "x" * (limit - 10)
    assert delivery.enqueue_refusal(brief) is None  # the brief alone fits
    with pytest.raises(AgentDeliveryError, match="over the 122880-byte limit"):
        manager.start("worker", cwd=str(tmp_path), brief=brief)
    assert not (manager.registry / "agents" / "worker").exists()
    assert fake.launched == []
    # A resumed brief takes the same preflight, and escapes count:
    # measuring the raw text would miss the expansion entirely.
    with pytest.raises(AgentDeliveryError, match="shown as escapes"):
        manager.start("again", cwd=str(tmp_path), resume="old-1",
                      brief="\x1b" * 30000)
    assert not (manager.registry / "agents" / "again").exists()
    # A whitespace-only brief refuses on its own bytes, because an
    # orientation above it isn't blank.
    with pytest.raises(AgentDeliveryError, match="empty or blank"):
        manager.start("blank", cwd=str(tmp_path), brief="  \n\t\u2028 ")
    assert not (manager.registry / "agents" / "blank").exists()
    assert delivery.enqueue_refusal("  \n\t ") is not None
    assert delivery.enqueue_refusal("\x1c") is None  # shown, so not blank


def test_a_revive_carry_copies_the_order_whole(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive

    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    archive = tmp_path / "archive"
    queue = str(archive / "queue")
    delivery.enqueue(queue, "carried work", message_id="old-1")
    delivery.enqueue(queue, "the teaching", message_id="teach-1",
                     delivery_order=delivery.DeliveryBarrier(0))
    _edit(archive / "queue" / "inbox" / "old-1.json", queued_at=time.time() - 3600)
    carried = revive._carry_over_queue(manager, "worker", archive)
    assert sorted(str(row["id"]) for row in carried["carried"]) == ["old-1", "teach-1"]
    assert json.loads(_queue_path(manager, "worker", "inbox", "teach-1").read_text())[
        "delivery_order"] == {"kind": "barrier", "sequence": 0}
    _pane(fake, monkeypatch, "blocked", _DIALOG)
    assert manager.drain("worker", ready_timeout=0).delivered == ()
    _pane(fake, monkeypatch, "idle")
    assert manager.drain("worker").delivered == ("teach-1", "old-1")
    assert fake.submitted == ["the teaching", "carried work"]


def test_a_revive_carry_copies_tombstones_and_sidecars_raw(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A tombstone and a failure sidecar aren't the carry's to read.
    # Parsing them let a deeply nested unknown tombstone or sidecar
    # crash the carry part-way through the new queue, and a torn one
    # had always done the same; Rust copies both raw. The prompts
    # themselves still go through the document reader, whose bound
    # the carried order now shares.
    from agentctl import revive

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    archive = tmp_path / "archive"
    old = archive / "queue"
    deep = "[" * 10000 + "]" * 10000
    raw_artifacts = {
        "cancel/ghost-deep.json": '{"id":"ghost-deep","reason":' + deep + "}",
        "cancel/ghost-torn.json": "{ torn",
        "cancel/ghost-surrogate.json": r'{"id":"ghost-surrogate","reason":"bad \ud800"}',
        "failed/deep-1.json.error": '{"x":' + deep + "}",
        "failed/torn-1.json.error": "{ torn",
        "failed/surrogate-1.json.error": r'{"error":"bad \ud800"}',
    }
    for relative, raw in raw_artifacts.items():
        path = old / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(raw, encoding="utf-8")
        os.chmod(path, 0o644)
    # A directory under a tombstone's name can't be copied or block
    # the carry; it stays in the archive.
    (old / "cancel/ghost-dir.json").mkdir()
    for identifier in ("deep-1", "torn-1", "surrogate-1"):
        (old / f"failed/{identifier}.json").write_text(json.dumps(
            {"id": identifier, "text": "filed work", "queued_at": 1.0}), encoding="utf-8")
    (old / "inbox").mkdir(parents=True, exist_ok=True)
    (old / "inbox/damaged.json").write_text(
        '{"id":"damaged","text":"t","queued_at":123.0,"not_after":' + deep + "}",
        encoding="utf-8")
    (old / "inbox/later.json").write_text(json.dumps(
        {"id": "later", "text": "later work", "queued_at": 2.0}), encoding="utf-8")
    (old / "cancelled").mkdir(parents=True, exist_ok=True)
    (old / "cancelled/settled.json").write_text(json.dumps(
        {"id": "settled", "text": "settled work", "queued_at": 1.0,
         "cancel_reason": "expired", "cancel_detail": "too late"}), encoding="utf-8")

    # The order gives a file the reader will skip no timed place, and
    # a stamp no float holds is untimed rather than an overflow.
    assert revive._carried_order(old / "inbox/damaged.json")[0] is True
    huge = old / "huge.json"
    # A prompt the queue reader accepts, so the order really reaches
    # the stamp no float holds rather than skipping the file first.
    huge.write_text(json.dumps(
        {"id": "huge", "text": "huge stamp", "queued_at": 10 ** 400}), encoding="utf-8")
    assert revive._carried_order(huge)[0] is True
    assert revive._carried_order(old / "inbox/later.json") == (False, 2.0, "later.json")

    carried = revive._carry_over_queue(manager, "worker", archive)

    new = Path(manager._queue("worker"))
    for relative, raw in raw_artifacts.items():
        copied = new / relative
        assert copied.read_bytes() == raw.encode("utf-8"), relative
        assert copied.stat().st_mode & 0o777 == 0o600, relative
    assert not (new / "cancel/ghost-dir.json").exists()
    assert (old / "cancel/ghost-dir.json").is_dir()
    assert [row["id"] for row in carried["carried"]] == ["later"]
    assert not (new / "inbox/damaged.json").exists()
    assert json.loads((new / "cancelled/settled.json").read_text())["cancel_detail"] == "too late"
    assert sorted(str(row["id"]) for row in carried["archived"]) == [
        "deep-1", "settled", "surrogate-1", "torn-1"]


def test_a_revive_carry_reads_prompts_through_the_queue_reader(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The raw copy couldn't block the carry, but the prompt reader
    # beside it was a plain read_text that borrowed only the queue
    # reader's shape bound. A FIFO in any lane blocked the carry
    # indefinitely while it held the new queue's delivery lock, a
    # symlink to a valid document outside the queue carried in, and
    # a failed, in-flight or cancelled document with no text came
    # over where Rust's load_message skips it. The carried order
    # read the same plain way. A sidecar copied raw can also be no
    # UTF-8 at all, which the status counter then has to skip rather
    # than crash every status and list row on.
    from agentctl import revive

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    archive = tmp_path / "archive"
    old = archive / "queue"
    lanes = ("inbox", "inbox.v2", "inflight", "failed", "cancelled",
             "failed-archive-2026-12-24")
    for lane in lanes:
        (old / lane).mkdir(parents=True, exist_ok=True)
        os.mkfifo(old / lane / f"fifo-{lane.replace('.', '-').replace('/', '-')}.json",
                  mode=0o600)
    outside = tmp_path / "outside.json"
    outside.write_text(json.dumps(
        {"id": "linked", "text": "outside work", "queued_at": 1.0}), encoding="utf-8")
    (old / "inbox/linked.json").symlink_to(outside)
    (old / "failed/linked-failed.json").symlink_to(outside)
    (old / "inbox/dir-prompt.json").mkdir()
    for lane in ("inbox", "inflight", "failed", "cancelled"):
        (old / lane / f"notext-{lane}.json").write_text(json.dumps(
            {"id": f"notext-{lane}", "queued_at": 1.0}), encoding="utf-8")
        (old / lane / f"empty-{lane}.json").write_text(json.dumps(
            {"id": f"empty-{lane}", "text": "", "queued_at": 1.0}), encoding="utf-8")
    (old / "failed/bad-id.json").write_text(json.dumps(
        {"id": 7, "text": "filed work", "queued_at": 1.0}), encoding="utf-8")
    # Work that really carries, behind every damaged shape above.
    (old / "failed/bad-1.json").write_text(json.dumps(
        {"id": "bad-1", "text": "filed work", "queued_at": 1.0}), encoding="utf-8")
    sidecar = b'{"error": "\xff archived by revive"}'
    (old / "failed/bad-1.json.error").write_bytes(sidecar)
    (old / "inflight/uncertain.json").write_text(json.dumps(
        {"id": "uncertain", "text": "half typed", "queued_at": 1.0}), encoding="utf-8")
    (old / "cancelled/settled.json").write_text(json.dumps(
        {"id": "settled", "text": "settled work", "queued_at": 1.0,
         "cancel_reason": "expired", "cancel_detail": "too late"}), encoding="utf-8")
    (old / "inbox/later.json").write_text(json.dumps(
        {"id": "later", "text": "later work", "queued_at": 2.0}), encoding="utf-8")
    (old / "inbox.v2/later-v2.json").write_text(json.dumps(
        {"id": "later-v2", "text": "later v2 work", "queued_at": 3.0}), encoding="utf-8")

    # The order blocks on nothing and gives a skipped file no timed
    # place, the symlink and the no-text document included.
    assert revive._carried_order(old / "inbox/fifo-inbox.json")[0] is True
    assert revive._carried_order(old / "inbox/linked.json")[0] is True
    assert revive._carried_order(old / "inbox/notext-inbox.json")[0] is True
    assert revive._carried_order(old / "inbox/later.json") == (False, 2.0, "later.json")

    carried = revive._carry_over_queue(manager, "worker", archive)

    new = Path(manager._queue("worker"))
    assert sorted(str(row["id"]) for row in carried["carried"]) == ["later", "later-v2"]
    assert sorted(str(row["id"]) for row in carried["archived"]) == [
        "bad-1", "settled", "uncertain"]
    assert [row["id"] for row in carried["uncertain"]] == ["uncertain"]
    for lane in lanes:
        standing = {path.name for path in (new / lane).glob("*.json")} \
            if (new / lane).is_dir() else set()
        assert not {name for name in standing
                    if name.startswith(("fifo-", "notext-", "empty-", "linked",
                                        "dir-prompt", "bad-id"))}, (lane, standing)
    assert (new / "failed/bad-1.json.error").read_bytes() == sidecar
    assert (new / "failed/bad-1.json.error").stat().st_mode & 0o777 == 0o600
    assert (new / "inbox/later.json").exists()
    assert (new / "inbox.v2/later-v2.json").exists()
    # Carried, then counted: the settled copy and the uncertain
    # filing's readable sidecar count, the bad-UTF-8 one doesn't,
    # and the real status row doesn't crash on it.
    assert manager._queued_archived_undelivered("worker") == 2
    assert manager.status("worker")["queued_archived_undelivered"] == 2


def test_a_turn_runner_pair_that_cannot_queue_never_launches(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The worker's own queue, made to fail on the follow-up: nothing
    # may be running afterwards, and no turn of the attempt stands.
    from agentctl.foreign import lib

    base = tmp_path / "subagents"
    monkeypatch.setattr(lib, "BASE", base)
    monkeypatch.setattr(lib, "STATE", base / "state")
    monkeypatch.setattr(lib, "ARCHIVE", base / "state" / "_archive")
    monkeypatch.setattr(lib, "REGISTRY", base / "registry.json")
    monkeypatch.setattr(lib, "LOCKFILE", base / ".registry.lock")
    monkeypatch.setattr(lib, "EVENT_LOG", base / "state" / "events.jsonl")
    monkeypatch.setattr(lib, "EVENT_LOCKFILE", base / "state" / ".events.lock")
    monkeypatch.setattr(lib, "BACKEND_CONFIG", base / "backend.json")
    monkeypatch.setattr(lib, "PROJECT_DEFAULTS_CONFIG", base / "project_defaults.json")
    monkeypatch.setattr(lib, "backend_available", lambda _backend: True)
    monkeypatch.setattr(lib, "orphan_window_exists", lambda _backend, _name: False)
    monkeypatch.setattr(lib, "gc", lambda: [])
    launched: list[object] = []

    def record_launch(*args: object) -> str:
        launched.append(args)
        return "original:worker"

    monkeypatch.setattr(lib, "launch_window", record_launch)
    real_enqueue = lib.enqueue_message
    calls: list[str] = []

    def flaky(name: str, text: str, model: str | None) -> int:
        calls.append(text)
        if len(calls) == 2:
            raise OSError("the disk said no")
        return real_enqueue(name, text, model)

    monkeypatch.setattr(lib, "enqueue_message", flaky)
    with pytest.raises(lib.AgentOperationError, match="nothing is running"):
        lib.bring_up_agent("worker", cwd=str(tmp_path), brief="/goal finish it",
                           follow_up="the teaching", backend="tmux", mode="headless")
    assert launched == [] and lib.read_registry() == {}
    assert list(lib.inbox_dir("worker").glob("*.json")) == []

    # And the pair that queues stands in sequence before the launch.
    monkeypatch.setattr(lib, "enqueue_message", real_enqueue)
    seen: list[list[str]] = []

    def launch(*_args: object) -> str:
        seen.append([json.loads(path.read_text())["text"]
                     for path in sorted(lib.inbox_dir("worker").glob("*.json"))])
        return "original:worker"

    monkeypatch.setattr(lib, "launch_window", launch)
    lib.bring_up_agent("worker", cwd=str(tmp_path), brief="/goal finish it",
                       follow_up="the teaching", backend="tmux", mode="headless")
    assert seen == [["/goal finish it", "the teaching"]]


def test_the_attempt_bound_stays_and_an_unusable_key_warns(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _edit(_queue_path(manager, "worker", "inbox", "teach-1"), delivery_attempts=3)
    drained = manager.drain("worker", max_attempts=3)
    # At the queue's own bound the barrier is filed, exactly as in Rust,
    # and the gate ranks the filing so the work behind it stays held in
    # the very drain that filed it. A pending item at the bound would
    # leave the operator no requeue path at all.
    assert drained.quarantined == ("teach-1",)
    assert drained.delivered == () and fake.submitted == []
    assert _queue_path(manager, "worker", "failed", "teach-1").exists()
    held = manager.receipt("worker", "old-1")[0]
    assert held["state"] == "held" and held["deadline"] is None
    assert "filed failed and keeps holding" in str(held["reason"])
    # Carried work doesn't quietly expire while it waits for an operator.
    queue = str(_queue_path(manager, "worker", "inbox", "old-1").parent.parent)
    _edit(_queue_path(manager, "worker", "inbox", "old-1"), queued_at=0.0)
    assert delivery.expire_pending(queue, 60.0, time.time()) == []

    (manager.registry / "settings.json").write_text(
        '{"done_markers": ["*DONE:"]}', encoding="utf-8")
    os.chmod(manager.registry / "settings.json", 0o600)
    monkeypatch.delenv("AGENTCTL_AGENT", raising=False)
    assert "DONE:" in manager.orientation_text()
    assert capsys.readouterr().err.startswith("agentctl: done_markers in ")
    manager.orientation_text()
    assert "using DONE: and BLOCKED:" in capsys.readouterr().err


def test_crash_recovery_and_an_archive_keep_holding_the_queue(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Python can drain a Rust revive queue whenever nothing sits in
    # inbox.v2/, and this edition has no stranded flush: a tracked
    # barrier whose process died files failed here. The backlog still
    # mustn't type in that same drain.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    _edit(_queue_path(manager, "worker", "inbox", "teach-1"),
          paste_tracking=True, paste_started_at=time.time(), inflight_from="inbox",
          possibly_submitted=True)
    os.replace(_queue_path(manager, "worker", "inbox", "teach-1"),
               _queue_path(manager, "worker", "inflight", "teach-1"))
    drained = manager.drain("worker")
    assert drained.quarantined == ("teach-1",) and drained.delivered == ()
    assert fake.submitted == []
    assert manager.receipt("worker", "old-1")[0]["state"] == "held"
    # Acknowledging the failure is tidying, not an operator's word.
    queue = _queue_path(manager, "worker", "inbox", "old-1").parent.parent
    archive = queue / "failed-archive-2026-12-16"
    archive.mkdir(mode=0o700)
    os.replace(queue / "failed" / "teach-1.json", archive / "teach-1.json")
    assert manager.drain("worker").delivered == ()
    assert fake.submitted == []
    # A requeue reaches the archive and the queue goes in order.
    delivery.requeue_failed_id(str(queue), "teach-1", str(archive / "teach-1.json"))
    assert manager.drain("worker").delivered == ("teach-1", "old-1")
    assert fake.submitted == ["the teaching", "carried work"]


def test_a_failed_slash_releases_its_teaching_and_status_names_no_held_slash(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "goal-1", "/goal finish it")
    _queue_ordered(manager, "worker", "teach-1", "the teaching",
                   delivery.DeliveryAfter("goal-1"))
    os.replace(_queue_path(manager, "worker", "inbox", "goal-1"),
               _queue_path(manager, "worker", "failed", "goal-1"))
    assert manager.drain("worker").delivered == ("teach-1",)

    _queue_ordered(manager, "worker", "goal-2", "/goal again")
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _queue_ordered(manager, "worker", "bar-1", "the teaching", delivery.DeliveryBarrier(0))
    _pane(fake, monkeypatch, "working")
    assert "head_of_line_block" not in manager.status("worker")


def test_a_journal_rerun_checks_phase_text_and_order(tmp_path: Path) -> None:
    from agentctl.agent import InternalQueueItem, Target, queue_internal_items

    target = Target(pane_id="w1:p1", session_agent="codex", session_value="s-1",
                    expected_agent="codex", expected_workspace="acme", expected_cwd=None)
    # The kinds production queues this pair with: the teaching carries
    # no task, while the fresh notice tells the lane to continue one.
    pair = (InternalQueueItem("teach-1", "the teaching", delivery.DeliveryBarrier(0),
                              send_kind="orientation"),
            InternalQueueItem("notice-1", "the notice", delivery.DeliveryBarrier(1),
                              send_kind="brief"))
    for label in ("failed", "expired", "order", "text", "cancelled", "processed"):
        queue = tmp_path / label
        assert queue_internal_items(str(queue), target, pair) == [True, True]
        assert queue_internal_items(str(queue), target, pair) == [False, False]
        teach = queue / "inbox" / "teach-1.json"
        if label == "failed":
            os.replace(teach, queue / "failed" / "teach-1.json")
            (queue / "inbox" / "notice-1.json").unlink()
        elif label in ("expired", "cancelled"):
            _edit(teach, cancel_reason=label)
            (queue / "cancelled").mkdir(mode=0o700, exist_ok=True)
            os.replace(teach, queue / "cancelled" / "teach-1.json")
            (queue / "inbox" / "notice-1.json").unlink()
        elif label == "order":
            _edit(teach, delivery_order={"kind": "barrier", "sequence": 7})
            (queue / "inbox" / "notice-1.json").unlink()
        elif label == "text":
            _edit(teach, text="another teaching")
            (queue / "inbox" / "notice-1.json").unlink()
        else:
            os.replace(teach, queue / "processed" / "teach-1.json")
        if label == "cancelled":
            assert queue_internal_items(str(queue), target, pair) == [False, True]
        elif label == "processed":
            assert queue_internal_items(str(queue), target, pair) == [False, False]
        else:
            with pytest.raises(AgentDeliveryError, match="teach-1"):
                queue_internal_items(str(queue), target, pair)
            assert not (queue / "inbox" / "notice-1.json").exists(), label
        if label == "failed":
            _edit(queue / "failed" / "teach-1.json",
                  delivery_order_released_at=time.time())
            assert queue_internal_items(str(queue), target, pair) == [False, True]


def _published_revive(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        fresh: dict[str, object] | None,
        items: list[tuple[str, str, delivery.DeliveryOrder | None]],
        processed: list[tuple[str, str]] | None = None,
        settled: list[tuple[str, str, str, delivery.DeliveryOrder | None]] | None = None,
) -> tuple[object, FakeManagedClient, AgentRecord]:
    """A Rust revive that crashed just after publication.

    The candidate is live, the old generation is archived with its
    queue, and the journal stands at ``published`` carrying the
    fresh start this edition never plans for itself. Its finish
    path skips candidate verification for a published candidate,
    which is exactly where the teaching used to get lost.
    """
    from agentctl import revive as recovery

    from .test_agentctl_lifecycle import prepare_revive

    tmp_path.mkdir(parents=True, exist_ok=True)
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    for identifier, text, order in items:
        delivery.enqueue(str(queue), text, message_id=identifier, delivery_order=order,
                         no_derived_sender=order is not None)
        _edit(queue / "inbox" / f"{identifier}.json", queued_at=time.time() - 3600)
    for identifier, text in processed or []:
        lane = queue / "processed"
        lane.mkdir(mode=0o700, parents=True, exist_ok=True)
        delivery._atomic_json(str(lane / f"{identifier}.json"),
                              {"id": identifier, "text": text, "queued_at": 1.0})
    for lane_name, identifier, text, order in settled or []:
        lane = queue / lane_name
        lane.mkdir(mode=0o700, parents=True, exist_ok=True)
        document: dict[str, object] = {
            "id": identifier, "text": text, "queued_at": time.time() - 3600,
            "delivery_attempts": 3,
            "delivery_error": "the paste may have been submitted"}
        if order is not None:
            document[delivery.DELIVERY_ORDER] = delivery._delivery_order_document(
                order, identifier)
        delivery._atomic_json(str(lane / f"{identifier}.json"), document)
        delivery._atomic_json(str(lane / f"{identifier}.json.error"),
                              {"error": "the paste may have been submitted"})
    real_write = recovery._write_journal
    fired = False

    def write(journal_manager: object, journal: dict[str, object]) -> None:
        nonlocal fired
        if fresh is not None:
            journal["fresh"] = fresh
        real_write(journal_manager, journal)  # type: ignore[arg-type]
        if journal["phase"] == "published" and not fired:
            fired = True
            raise AgentDeliveryError("injected crash after publication")

    monkeypatch.setattr(recovery, "_write_journal", write)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker", expected_token=old.token)
    monkeypatch.setattr(recovery, "_write_journal", real_write)
    assert fired and list((manager.registry / ".revives").glob("*.json"))
    fake.submitted.clear()
    return manager, fake, old


def _restart_journal(
        manager: object, old: AgentRecord, document: dict[str, object]) -> None:
    restarts = cast(Sessions, manager).registry / ".restarts"
    restarts.mkdir(mode=0o700, parents=True, exist_ok=True)
    delivery._atomic_json(str(restarts / f"{old.token}.json"), {
        "schema": "agentctl-restart/v1", "name": "worker", "token": old.token,
        **document})


def _assert_restart_journal_fences_revive(
        manager: object, fake: FakeManagedClient, old: AgentRecord) -> None:
    # This edition writes no restart journal, so it owns neither
    # half of a switch or replace pair. The dry plan blocks on the
    # same words the real completion refuses with, and both name
    # the Rust rerun that owns the pair instead of finishing the
    # revive over bytes that journal pins.
    refusal = (
        "revive refused: 'worker' also carries a pending restart journal "
        "(an interrupted restart, harness switch, or replace); rerun that "
        "restart, switch, or replace with the same flags in the Rust "
        "edition first; nothing was changed")
    registry = cast(Sessions, manager).registry
    before = {str(path.relative_to(registry)): path.read_bytes()
              for path in sorted(registry.rglob("*"))
              if path.is_file() and not path.is_symlink()}
    plan = cast(Sessions, manager).revive(
        "worker", dry_run=True, expected_token=old.token)
    assert plan["action"] == "blocked", plan
    assert plan["transaction_phase"] == "published", plan
    assert plan["reason"] == refusal, plan
    with pytest.raises(AgentRefused) as raised:
        cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert str(raised.value) == refusal
    assert fake.submitted == []
    assert {str(path.relative_to(registry)): path.read_bytes()
            for path in sorted(registry.rglob("*"))
            if path.is_file() and not path.is_symlink()} == before


def test_python_finishes_a_published_fresh_journal_before_its_queue(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    notice = "You are worker, restarted fresh after an outage."
    manager, fake, old = _published_revive(
        tmp_path, monkeypatch,
        {"session": "fresh-session", "reason": "Muse conversation was not recorded",
         "notice": notice},
        [("m-1", "carried work", None),
         ("old-teach", "the old conversation's teaching", delivery.DeliveryBarrier(0))])
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    assert fake.submitted == [taught, notice, "carried work"], result
    assert cast(dict[str, object], result["orientation"])["delivered"] is True
    assert cast(dict[str, object], result["orientation"])["notice_delivered"] is True
    # The old teaching was superseded by name, not carried in to
    # hold or teach this conversation.
    queue = Path(cast(Sessions, manager)._queue("worker"))
    aside = json.loads((queue / "cancelled" / "old-teach.json").read_text())
    assert aside["cancel_reason"] == "superseded" and "superseded_by" in aside
    assert not list((cast(Sessions, manager).registry / ".revives").glob("*.json"))


def test_a_failed_python_carry_keeps_the_journal_for_a_rerun(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The carry used to run after the journal went, with its
    # OSError caught into a result field, so one write failure lost
    # a resumed lane's pending barrier and its queue for good.
    from agentctl import revive as recovery

    manager, fake, old = _published_revive(
        tmp_path, monkeypatch, None,
        [("m-1", "carried work", None),
         ("teach-1", "the teaching", delivery.DeliveryBarrier(0))])
    real_carry = recovery._carry_over_queue

    def broken(*_args: object, **_kwargs: object) -> dict[str, list[dict[str, object]]]:
        raise OSError("the disk said no")

    monkeypatch.setattr(recovery, "_carry_over_queue", broken)
    with pytest.raises(AgentDeliveryError, match="revive state retained"):
        cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert list((cast(Sessions, manager).registry / ".revives").glob("*.json"))
    assert fake.submitted == []
    monkeypatch.setattr(recovery, "_carry_over_queue", real_carry)
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert fake.submitted == ["the teaching", "carried work"], result
    assert "orientation" not in result
    assert not list((cast(Sessions, manager).registry / ".revives").glob("*.json"))


def test_python_leaves_a_replace_pair_to_rust_and_orders_its_published_brief_alone(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # This edition has no replace and writes no restart journal,
    # so a published revive standing beside one isn't its pair to
    # finish. That journal holds the journalled prompt, which
    # means judging it -- including whether an older build's
    # delivered brief left the fresh lane untaught -- belongs to
    # the Rust rerun the refusal names, untouched either way.
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    brief = (f"[from coordinator via agentctl]\n[agentctl replace] You are worker.\n\n"
             f"{taught}\n\n## Your task\n\nNew work")

    def ordered(root: Path) -> tuple[object, FakeManagedClient, AgentRecord]:
        return _published_revive(
            root, monkeypatch,
            {"session": "fresh-session", "reason": "replace", "brief_id": "brief-1"},
            [("m-1", "carried work", None), ("brief-1", brief, None),
             ("old-teach", "the old teaching", delivery.DeliveryBarrier(0))])

    manager, fake, old = ordered(tmp_path / "paired")
    _restart_journal(manager, old, {
        "phase": "exited", "harness_switch": {"session": "fresh-session"},
        "replace": {"brief": brief, "message_id": "brief-1"}})
    _assert_restart_journal_fences_revive(manager, fake, old)

    # The legacy shape gets the same fence rather than a Python
    # `orientation_gap`: no late barrier can stand in front of a
    # delivered brief, but naming that gap takes the prompt in
    # the restart journal, and that journal is Rust's to close.
    legacy = ("[from coordinator via agentctl]\n[agentctl replace] You are worker.\n\n"
              "## Your task\n\nNew work")
    manager, fake, old = _published_revive(
        tmp_path / "legacy", monkeypatch,
        {"session": "fresh-session", "reason": "replace", "brief_id": "brief-1"},
        [("m-1", "carried work", None)], processed=[("brief-1", legacy)])
    _restart_journal(manager, old, {
        "phase": "exited", "harness_switch": {"session": "fresh-session"},
        "replace": {"brief": legacy, "message_id": "brief-1"}})
    _assert_restart_journal_fences_revive(manager, fake, old)

    # The published journal on its own, with no restart neighbour
    # pinning its bytes, is still this edition's to finish. The
    # brief its `fresh` field names carries the teaching, so no
    # generic barrier stands beside it, and the brief itself
    # takes the barrier an older build didn't give it.
    manager, fake, old = ordered(tmp_path / "published")
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert "orientation" not in result, result
    assert fake.submitted == [brief, "carried work"], result
    queue = Path(cast(Sessions, manager)._queue("worker"))
    stored = json.loads((queue / "processed" / "brief-1.json").read_text())
    assert stored["delivery_order"] == {"kind": "barrier", "sequence": 0}
    assert (queue / "cancelled" / "old-teach.json").is_file()
    assert not list((cast(Sessions, manager).registry / ".revives").glob("*.json"))


_ACKED = "failed-archive-2026-12-16"


def _copies(queue: Path, identifier: str) -> list[Path]:
    return sorted(queue.glob(f"*/{identifier}.json"))


def test_python_carry_keeps_an_acknowledged_barrier_and_a_fresh_revive_supersedes_it(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Acknowledging a failed digest is tidying, not an operator's
    # word about the teaching. The carry used to read failed/ alone,
    # so a barrier the ack had moved to a dated archive lost its
    # hold at the revive and the old queue typed untaught.
    manager, fake, old = _published_revive(
        tmp_path / "resumed", monkeypatch, None,
        [("m-1", "carried work", None)],
        settled=[(_ACKED, "teach-1", "the teaching", delivery.DeliveryBarrier(0)),
                 (_ACKED, "old-failed", "an ordinary failure", None),
                 (_ACKED, "after-1", "a teaching behind a slash",
                  delivery.DeliveryAfter("m-1"))])
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    queue = Path(cast(Sessions, manager)._queue("worker"))
    # Same-named archive, sidecar and all, and still holding: the
    # revive's own drain and a second one type nothing behind it.
    assert (queue / _ACKED / "teach-1.json").is_file(), result
    assert (queue / _ACKED / "teach-1.json.error").is_file(), result
    assert fake.submitted == [], result
    assert cast(Sessions, manager).drain("worker").delivered == ()
    assert fake.submitted == []
    held = cast(Sessions, manager).receipt("worker", "m-1")[0]
    assert held["state"] == "held" and "teach-1" in str(held["reason"]), held
    # Only the barrier had force left. An ordinary acknowledged
    # failure, and a failed dependency, stay forensic in the archive.
    assert _copies(queue, "old-failed") == [] and _copies(queue, "after-1") == []
    # An operator's requeue is the word that ends the hold, which
    # also proves this pane would have typed all along.
    delivery.requeue_failed_id(str(queue), "teach-1", str(queue / _ACKED / "teach-1.json"))
    assert cast(Sessions, manager).drain("worker").delivered == ("teach-1", "m-1")
    assert fake.submitted == ["the teaching", "carried work"]

    # A fresh conversation supersedes the same filing instead: the
    # old teaching mustn't hold or teach it, wherever the ack put it.
    notice = "You are worker, restarted fresh after an outage."
    manager, fake, old = _published_revive(
        tmp_path / "fresh", monkeypatch,
        {"session": "fresh-session", "reason": "Muse conversation was not recorded",
         "notice": notice},
        [("m-1", "carried work", None)],
        settled=[(_ACKED, "old-teach", "the old conversation's teaching",
                  delivery.DeliveryBarrier(0)),
                 (_ACKED, "old-failed", "an ordinary failure", None)])
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    assert fake.submitted == [taught, notice, "carried work"], result
    queue = Path(cast(Sessions, manager)._queue("worker"))
    assert _copies(queue, "old-teach") == [queue / "cancelled" / "old-teach.json"]
    aside = json.loads((queue / "cancelled" / "old-teach.json").read_text())
    assert aside["cancel_reason"] == "superseded", aside
    assert aside["superseded_by"] == cast(
        dict[str, object], result["orientation"])["message_id"], aside
    assert _copies(queue, "old-failed") == []


def test_python_carry_keeps_an_acknowledged_replace_brief_as_its_barrier(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The brief is the one ordering item a fresh carry mustn't
    # supersede, and it carries even when an older build queued it
    # as an ordinary prompt and an ack then archived its failure.
    # Only the archive held it, so dropping it would lose the
    # judged brief and let the carried queue type without it. A
    # restart journal beside that same journal changes who may
    # do the carry, though: the pair belongs to the Rust rerun,
    # and this edition leaves every byte where it found it.
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    brief = (f"[from coordinator via agentctl]\n[agentctl replace] You are worker.\n\n"
             f"{taught}\n\n## Your task\n\nNew work")

    def acknowledged(root: Path) -> tuple[object, FakeManagedClient, AgentRecord]:
        return _published_revive(
            root, monkeypatch,
            {"session": "fresh-session", "reason": "replace", "brief_id": "brief-1"},
            [("m-1", "carried work", None)],
            settled=[(_ACKED, "brief-1", brief, None),
                     (_ACKED, "old-teach", "the old teaching", delivery.DeliveryBarrier(0)),
                     (_ACKED, "old-failed", "an ordinary failure", None)])

    manager, fake, old = acknowledged(tmp_path / "paired")
    _restart_journal(manager, old, {
        "phase": "exited", "harness_switch": {"session": "fresh-session"},
        "replace": {"brief": brief, "message_id": "brief-1"}})
    _assert_restart_journal_fences_revive(manager, fake, old)

    manager, fake, old = acknowledged(tmp_path / "published")
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert "orientation" not in result, result
    queue = Path(cast(Sessions, manager)._queue("worker"))
    # One copy, in the same-named archive, now carrying the barrier
    # the older build didn't give it, so nothing types behind it.
    assert _copies(queue, "brief-1") == [queue / _ACKED / "brief-1.json"], result
    stored = json.loads((queue / _ACKED / "brief-1.json").read_text())
    assert stored["delivery_order"] == {"kind": "barrier", "sequence": 0}, stored
    assert (queue / _ACKED / "brief-1.json.error").is_file(), result
    assert fake.submitted == [], result
    held = cast(Sessions, manager).receipt("worker", "m-1")[0]
    assert held["state"] == "held" and "brief-1" in str(held["reason"]), held
    # The old conversation's ordering went the fresh way, and the
    # ordinary acknowledged failure didn't come over at all.
    aside = json.loads((queue / "cancelled" / "old-teach.json").read_text())
    assert aside["cancel_reason"] == "superseded", aside
    assert _copies(queue, "old-failed") == []


def test_python_finish_judges_the_teaching_pair_whole(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Rust judges the teaching and its notice before anything
    # writes. This edition used to check standing first, so a failed
    # teaching counted as done, the old queue carried in behind it,
    # and the journal went: the edition decided the outcome.
    notice = "You are worker, restarted fresh after an outage."
    manager, fake, old = _published_revive(
        tmp_path, monkeypatch,
        {"session": "fresh-session", "reason": "Muse conversation was not recorded",
         "notice": notice},
        [("m-1", "carried work", None),
         ("old-teach", "the old conversation's teaching", delivery.DeliveryBarrier(0))])
    # An earlier finish queued the teaching and a drain filed it
    # failed before the crash this journal survived.
    digest = hashlib.sha256(b"fresh-session").hexdigest()[:16]
    identifier, notice_id = f"orientation-{digest}", f"fresh-notice-{digest}"
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    queue = Path(cast(Sessions, manager)._queue("worker"))
    (queue / "failed").mkdir(mode=0o700, parents=True, exist_ok=True)
    delivery._atomic_json(str(queue / "failed" / f"{identifier}.json"), {
        "id": identifier, "text": taught, "queued_at": time.time() - 60,
        "delivery_attempts": 3, "delivery_error": "the paste may have been submitted",
        "delivery_order": {"kind": "barrier", "sequence": 0}})
    with pytest.raises(AgentDeliveryError, match="filed failed"):
        cast(Sessions, manager).revive("worker", expected_token=old.token)
    # The journal stands, and the refusal wrote nothing: no notice
    # half of the pair, and no queue carried in behind a teaching
    # nobody has answered.
    assert list((cast(Sessions, manager).registry / ".revives").glob("*.json"))
    assert fake.submitted == []
    assert _copies(queue, notice_id) == []
    assert _copies(queue, "m-1") == [] and _copies(queue, "old-teach") == []
    assert _copies(queue, identifier) == [queue / "failed" / f"{identifier}.json"]
    # Once an operator requeues the teaching, the same journal
    # finishes in order, exactly as the Rust rerun would.
    delivery.requeue_failed_id(str(queue), identifier, str(queue / "failed" / f"{identifier}.json"))
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert fake.submitted == [taught, notice, "carried work"], result
    assert not list((cast(Sessions, manager).registry / ".revives").glob("*.json"))


def test_python_finishes_the_journal_after_a_rust_cancel(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The other half of the Rust escape: its cancel reads the record
    # beside this journal now, and either shape it can leave — a
    # release stamp, or the tombstone a held delivery lock leaves
    # instead — lets this edition finish the same journal. A waiting
    # tombstone still refuses this edition's drain, so that variant
    # ends with the journal gone and the drain error recorded,
    # nothing lost.
    notice = "You are worker, restarted fresh after an outage."
    for variant in ("stamp", "tombstone"):
        root = tmp_path / variant
        root.mkdir()
        manager, fake, old = _published_revive(
            root, monkeypatch,
            {"session": "fresh-session", "reason": "Muse conversation was not recorded",
             "notice": notice},
            [("m-1", "carried work", None),
             ("old-teach", "the old conversation's teaching", delivery.DeliveryBarrier(0))])
        digest = hashlib.sha256(b"fresh-session").hexdigest()[:16]
        identifier = f"orientation-{digest}"
        taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
        queue = Path(cast(Sessions, manager)._queue("worker"))
        (queue / "failed").mkdir(mode=0o700, parents=True, exist_ok=True)
        filing = queue / "failed" / f"{identifier}.json"
        delivery._atomic_json(str(filing), {
            "id": identifier, "text": taught, "queued_at": time.time() - 60,
            "delivery_attempts": 3, "delivery_error": "the paste may have been submitted",
            "delivery_order": {"kind": "barrier", "sequence": 0}})
        with pytest.raises(AgentDeliveryError, match="cancel it with the Rust edition"):
            cast(Sessions, manager).revive("worker", expected_token=old.token)
        if variant == "stamp":
            _edit(filing, delivery_order_released_at=time.time())
        else:
            _tombstone(queue, identifier)
        result = cast(Sessions, manager).revive("worker", expected_token=old.token)
        assert not list((cast(Sessions, manager).registry / ".revives").glob("*.json")), result
        if variant == "stamp":
            assert fake.submitted == [notice, "carried work"], result
        else:
            assert result["queued_drain_error"], result
            assert (queue / "cancel" / f"{identifier}.json").is_file()
            assert _copies(queue, "m-1"), "the carried work stays queued"


def _failed_teaching(manager: object, fake: FakeManagedClient,
                     monkeypatch: pytest.MonkeyPatch, tmp_path: Path,
                     *, aged: bool = False) -> Path:
    """A queue whose teaching filed at the attempt bound, work held behind it."""
    cast(Sessions, manager).start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    queue = _queue_path(manager, "worker", "inbox", "old-1").parent.parent
    if aged:
        _edit(queue / "inbox" / "old-1.json", queued_at=time.time() - 7 * 3600)
    _edit(queue / "inbox" / "teach-1.json", delivery_attempts=3, tui_delivery_attempts=3,
          typing_began=True)
    cast(Sessions, manager).drain("worker")
    assert (queue / "failed" / "teach-1.json").is_file() and fake.submitted == []
    return queue


def test_an_archived_barriers_recheck_writes_the_archive_it_read(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The recheck used to derive failed/ from the identifier, so a
    # verdict-changing resend of an acknowledged barrier duplicated
    # it, and transcript proof then moved the copy while the archive
    # kept holding the queue with cancel answering too late.
    manager, fake = setup(tmp_path, monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path, aged=True)
    archive = queue / _ACKED
    archive.mkdir(mode=0o700)
    os.replace(queue / "failed" / "teach-1.json", archive / "teach-1.json")
    pane = manager.get("worker").pane_id
    assert pane is not None
    fake.staged[pane] = "the teaching"
    monkeypatch.setattr(fake, "read_screen", fake.read_scrollback)
    with pytest.raises(AgentDeliveryError, match="reached the target pane") as raised:
        manager.send("worker", "the teaching", message_id="teach-1")
    assert f"retained under {archive}" in str(raised.value), raised.value
    assert _copies(queue, "teach-1") == [archive / "teach-1.json"]
    stored = json.loads((archive / "teach-1.json").read_text())
    assert stored["reached_target"] == "proven", stored
    assert manager.receipt("worker", "teach-1")[0]["reached_target"] == "proven"

    # Transcript proof reclassifies that same archive copy, and the
    # ancient work it held drains rather than expiring.
    fake.staged.pop(pane)
    fake.transcripts.setdefault(pane, []).append("the teaching")
    assert manager.send("worker", "the teaching", message_id="teach-1").outcome == "delivered"
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]
    assert manager.drain("worker").delivered == ("old-1",)
    assert fake.submitted == ["carried work"]


def test_held_work_keeps_its_exemption_after_the_barrier_settles(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Cancelling a failed barrier is meant to release the backlog.
    # It used to expire ancient carried work at the next drain,
    # although its held receipt had promised no deadline.
    manager, fake = setup(tmp_path, monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path, aged=True)
    held = manager.receipt("worker", "old-1")[0]
    assert held["state"] == "held" and held["deadline"] is None
    old = json.loads((queue / "inbox" / "old-1.json").read_text())
    assert isinstance(old["delivery_order_held_at"], float), old
    # The release the Rust cancel records on the filing.
    _edit(queue / "failed" / "teach-1.json",
          delivery_order_released_at=time.time(),
          delivery_order_release_reason="not wanted")
    pending = manager.receipt("worker", "old-1")[0]
    assert pending["state"] == "pending" and pending["deadline"] is None
    assert manager.drain("worker").delivered == ("old-1",)
    assert fake.submitted == ["carried work"]
    assert not (queue / "cancelled" / "old-1.json").exists()

    # A limited drain that types the teaching and stops doesn't leave
    # the backlog to expire at a blocked pane or the drain after it.
    manager, fake = setup(tmp_path / "limited", monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    queue = _queue_path(manager, "worker", "inbox", "old-1").parent.parent
    _edit(queue / "inbox" / "old-1.json", queued_at=time.time() - 7 * 3600)
    assert manager.drain("worker", stop_after="teach-1").delivered == ("teach-1",)
    _pane(fake, monkeypatch, "blocked", _DIALOG)
    assert manager.drain("worker", ready_timeout=0).delivered == ()
    assert (queue / "inbox" / "old-1.json").is_file()
    _pane(fake, monkeypatch, "idle")
    assert manager.drain("worker").delivered == ("old-1",)

    # A barrier that settled before the stamp existed still rescues
    # the work it held, while work queued after it keeps the bound
    # and a writer's own not_after still ends stamped work.
    legacy = tmp_path / "legacy"
    delivery.enqueue(str(legacy), "old", message_id="old-1")
    delivery.enqueue(str(legacy), "later", message_id="later-1")
    delivery.enqueue(str(legacy), "bounded", message_id="bounded-1")
    delivery.enqueue(str(legacy), "teaching", message_id="teach-1",
                     delivery_order=delivery.DeliveryBarrier(0))
    os.replace(legacy / "inbox" / "teach-1.json", legacy / "failed" / "teach-1.json")
    _edit(legacy / "failed" / "teach-1.json", delivery_order_released_at=50000.0)
    _edit(legacy / "inbox" / "old-1.json", queued_at=0.0)
    _edit(legacy / "inbox" / "later-1.json", queued_at=60000.0)
    _edit(legacy / "inbox" / "bounded-1.json", queued_at=0.0,
          delivery_order_held_at=50000.0, not_after=1000)
    assert delivery.expire_pending(str(legacy), 3600.0, 100000.0) == [
        "bounded-1", "later-1"]
    old = json.loads((legacy / "inbox" / "old-1.json").read_text())
    assert old["delivery_order_held_at"] == 100000.0, old


def test_an_attempt_bound_filing_never_qualifies_for_a_requeue(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A settled empty composer judges only the latest attempt, and an
    # earlier one may have typed what has since scrolled away.
    manager, fake = setup(tmp_path, monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path)
    pane = manager.get("worker").pane_id
    assert pane is not None
    monkeypatch.setattr(fake, "read_screen", fake.read_scrollback)
    with pytest.raises(
            AgentDeliveryError,
            match="reached the delivery-attempt bound, so a later look cannot "
                  "prove non-arrival: earlier attempts may have typed"):
        manager.send("worker", "the teaching", message_id="teach-1")
    assert _copies(queue, "teach-1") == [queue / "failed" / "teach-1.json"]
    with pytest.raises(AgentDeliveryError, match="it will not be requeued"):
        delivery.requeue_failed_id(
            str(queue), "teach-1", str(queue / "failed" / "teach-1.json"))

    # The same shape without the out_of_attempts words is barred too,
    # while a never-typed filing at the count still requeues.
    document = json.loads((queue / "failed" / "teach-1.json").read_text())
    assert delivery._attempt_bound_filing(
        {**document, "delivery_error": "delivery stopped after 3 attempts"})
    assert not delivery._attempt_bound_filing(
        {**document, "delivery_error": "blocked", "possibly_submitted": False})

    # Transcript proof still reclassifies the filing delivered.
    fake.transcripts.setdefault(pane, []).append("the teaching")
    assert manager.send("worker", "the teaching", message_id="teach-1").outcome == "delivered"
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]


def test_a_queue_only_recheck_requeues_the_archived_barrier_itself(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    _queue_ordered(manager, "worker", "teach-1", "the teaching", delivery.DeliveryBarrier(0))
    queue = _queue_path(manager, "worker", "inbox", "old-1").parent.parent
    archive = queue / _ACKED
    archive.mkdir(mode=0o700)
    os.replace(queue / "inbox" / "teach-1.json", archive / "teach-1.json")
    _edit(archive / "teach-1.json", delivery_attempts=1, possibly_submitted=True,
          typing_began=True, delivery_error="the paste may have been submitted",
          reached_target="unproven", reached_pane="yes")
    monkeypatch.setattr(fake, "read_screen", fake.read_scrollback)
    assert manager.queue_only(
        "worker", "the teaching", message_id="teach-1").outcome == "pending"
    assert _copies(queue, "teach-1") == [queue / "inbox" / "teach-1.json"]
    assert manager.drain("worker").delivered == ("teach-1", "old-1")


def _mark_fresh(record: AgentRecord) -> None:
    record._unknown["fresh_revive"] = {
        "schema": "agentctl-fresh-revive/v1", "session": "fresh-session",
        "reason": "the operator asked for a fresh revive (--fresh)"}


def test_python_refuses_a_fresh_mark_it_didnt_journal(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A Rust `revive --fresh` that dies between the mark and the
    # journal. This edition used to resume the old session, write
    # a journal with no fresh field, and then fall back to the
    # stopped record's mark and teach that old conversation as
    # fresh, superseding its queue.
    from .test_agentctl_lifecycle import prepare_revive

    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    delivery.enqueue(str(queue), "carried work", message_id="m-1")
    _mark_fresh(old)
    manager._save(old)
    plan = cast(Sessions, manager).revive("worker", dry_run=True)
    assert plan["action"] == "blocked", plan
    assert "fresh-revive mark" in str(plan["reason"]), plan
    assert "Rust edition" in str(plan["reason"]), plan
    with pytest.raises(AgentDeliveryError, match="fresh-revive mark"):
        cast(Sessions, manager).revive("worker")
    with pytest.raises(AgentDeliveryError, match="fresh-revive mark"):
        cast(Sessions, manager).restart("worker")
    # Nothing launched, nothing journalled, and the queue the old
    # conversation still owns is where it was.
    assert fake.submitted == []
    assert not list((manager.registry / ".revives").glob("*.json")) \
        if (manager.registry / ".revives").is_dir() else True
    assert (queue / "inbox" / "m-1.json").is_file()
    assert manager.get("worker").token == old.token


def test_python_fences_a_switch_or_replace_journal_by_its_rust_rerun(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # This edition has neither verb, so its refusals name the
    # edition and the command that actually works. A plain restart
    # here used to exit the lane and revive it past the owed
    # handoff without naming it.
    from .test_agentctl_lifecycle import prepare_revive

    for label, document, words in (
            ("switch", {"harness_switch": {"from": "muse", "harness": "codex",
                                           "profile": "codex-fast",
                                           "session": "fresh-session"}},
             ("harness switch", "--switch-profile codex-fast",
              "--orientation-inspected")),
            ("replace", {"harness_switch": {"from": "codex", "harness": "codex",
                                            "profile": None,
                                            "session": "fresh-session"},
                         "replace": {"brief": "b", "message_id": "brief-1"}},
             ("replace", "agentctl replace worker", "--brief-inspected"))):
        (tmp_path / label).mkdir(parents=True)
        manager, fake, old = prepare_revive(tmp_path / label, monkeypatch)
        restarts = manager.registry / ".restarts"
        restarts.mkdir(mode=0o700, parents=True, exist_ok=True)
        journal = restarts / f"{old.token}.json"
        delivery._atomic_json(str(journal), {
            "schema": "agentctl-restart/v1", "name": "worker", "token": old.token,
            "phase": "handoff", "session": "fresh-session", **document})
        owed = journal.read_bytes()
        plan = cast(Sessions, manager).revive("worker", dry_run=True)
        assert plan["action"] == "blocked", (label, plan)
        for word in (*words, "Rust edition", "this edition has no"):
            assert word in str(plan["reason"]), (label, plan)
        with pytest.raises(AgentDeliveryError, match="interrupted"):
            cast(Sessions, manager).revive("worker")
        with pytest.raises(AgentDeliveryError, match="interrupted"):
            cast(Sessions, manager).restart("worker")
        assert journal.read_bytes() == owed, label
        assert manager.get("worker").token == old.token, label
        assert fake.submitted == [], label


def test_a_mark_fallback_needs_the_candidates_agreement() -> None:
    # The mirror cases. A journal with no fresh field whose
    # candidate asserted the old conversation was written by an
    # edition that never read the mark, in whichever edition now
    # finishes it; an older Rust candidate really did start on
    # the mark, and a harness that mints its own ids asserts
    # nothing at all.
    from agentctl import revive as recovery

    old = AgentRecord("worker", "tok", "claude", "/tmp", 1.0)
    _mark_fresh(old)

    def candidate(native: dict[str, str] | None, resume: str | None) -> AgentRecord:
        record = AgentRecord("worker", "tok-2", "claude", "/tmp", 1.0)
        record.native_session, record.resume = native, resume
        return record

    def native(session: str, source: str = "asserted") -> dict[str, str]:
        return {"schema": "agentctl-native-session/v1", "agent": "claude",
                "value": session, "source": source}

    assert recovery._fresh_start(
        {}, old, candidate(native("old-session"), "old-session")) is None
    assert recovery._fresh_start({}, old, candidate(None, "old-session")) is None
    fresh = recovery._fresh_start(
        {}, old, candidate(native("fresh-session"), "fresh-session"))
    assert fresh is not None and fresh["session"] == "fresh-session"
    assert recovery._fresh_start(
        {}, old, candidate(native("minted", "observed"), "minted")) is not None
    assert recovery._fresh_start({}, old, candidate(None, None)) is not None
    # The journal's own field still decides on its own, so a Rust
    # auto-fresh journal finishes here exactly as before.
    journal: dict[str, object] = {"fresh": {"session": "minted", "reason": "not recorded"}}
    assert recovery._fresh_start(
        journal, old, candidate(native("old-session"), "old-session")) == journal["fresh"]


def test_python_refuses_a_switch_pair_and_teaches_its_published_revive_alone(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Finishing the revive beside its switch used to land the
    # teaching and note that the handoff was still owed, but that
    # completion published and carried over bytes the restart
    # journal pins. The neighbour fence now refuses before
    # anything types, in the dry plan and for real, and its words
    # name the Rust rerun with the same flags rather than leaving
    # a clean result as the last anyone hears.
    def fresh(root: Path) -> tuple[object, FakeManagedClient, AgentRecord]:
        return _published_revive(
            root, monkeypatch,
            {"session": "fresh-session", "reason": "harness switch"},
            [("m-1", "carried work", None)])

    manager, fake, old = fresh(tmp_path / "paired")
    _restart_journal(manager, old, {
        "phase": "exited", "session": "fresh-session",
        "harness_switch": {"from": "muse", "harness": "codex",
                           "profile": "codex-fast", "session": "fresh-session"}})
    _assert_restart_journal_fences_revive(manager, fake, old)

    # Without that neighbour the published journal still finishes
    # here, and the teaching it decided lands before the queue.
    manager, fake, old = fresh(tmp_path / "published")
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    assert result["revived"] is True, result
    taught = orientation.render("worker", None, ["DONE:", "BLOCKED:"])
    assert fake.submitted == [taught, "carried work"], result
    assert "notes" not in result, result


def test_python_refuses_the_inspected_switch_flag_by_name(
        tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    # The flag exists here so the refusal can name the edition,
    # as --switch-profile already did, rather than reading as a
    # typo in a command the operator copied from a refusal.
    assert cli.main(["--registry", str(tmp_path / "registry"), "restart", "worker",
                     "--orientation-inspected"]) == 2
    assert "Rust edition" in capsys.readouterr().err


def _tombstone(queue: Path, identifier: str, reason: str = "lifted") -> None:
    # The exact document a contended Rust cancel writes when a drain
    # holds the lock; this edition has no cancel verb of its own.
    lane = queue / "cancel"
    lane.mkdir(mode=0o700, parents=True, exist_ok=True)
    delivery._atomic_json(str(lane / f"{identifier}.json"), {
        "id": identifier, "reason": reason, "cancelled_at": time.time()})


def _queue_doc(queue: Path, lane: str, identifier: str, text: str,
               **fields: object) -> None:
    directory = queue / lane
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    delivery._atomic_json(str(directory / f"{identifier}.json"), {
        "id": identifier, "text": text, "queued_at": time.time() - 60, **fields})


def test_python_carry_doesnt_manufacture_a_spent_tombstone(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The carry set a tombstoned prompt aside cancelled (and an
    # inflight one failed) and then copied every tombstone over
    # anyway. No drain had an item left to clear that tombstone
    # with, so this edition refused the new queue's sends and
    # drains for good, the revive's own drain included.
    from .test_agentctl_lifecycle import prepare_revive

    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    delivery.enqueue(str(queue), "hold the release", message_id="hold-1")
    delivery.enqueue(str(queue), "maybe typed", message_id="fly-1")
    delivery.enqueue(str(queue), "carried work", message_id="m-1")
    os.replace(queue / "inbox/fly-1.json", queue / "inflight/fly-1.json")
    _tombstone(queue, "hold-1")
    _tombstone(queue, "fly-1")
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    queue = Path(cast(Sessions, manager)._queue("worker"))
    assert fake.submitted == ["carried work"], result
    assert _copies(queue, "hold-1") == [queue / "cancelled/hold-1.json"], result
    assert _copies(queue, "fly-1") == [queue / "failed/fly-1.json"], result
    assert not list((queue / "cancel").glob("*.json")), result
    # The queue isn't poisoned afterwards either.
    delivery.enqueue(str(queue), "later work", message_id="later-1")
    assert cast(Sessions, manager).drain("worker").delivered == ("later-1",)
    assert fake.submitted == ["carried work", "later work"]


def test_python_carry_keeps_a_tombstone_that_still_has_work(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The tempting wrong fix drops every settled-adjacent tombstone.
    # A failed barrier's tombstone is the operator's only release
    # record until a Rust drain settles it, and an unknown id's is
    # the documented promise that a later arrival is set aside too.
    from .test_agentctl_lifecycle import prepare_revive

    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    delivery.enqueue(str(queue), "carried work", message_id="m-1")
    _queue_doc(queue, "failed", "teach-1", "the teaching", delivery_attempts=3,
               delivery_error="the paste may have been submitted",
               delivery_order={"kind": "barrier", "sequence": 0})
    _tombstone(queue, "teach-1", "the operator set it aside")
    _tombstone(queue, "future-1", "retract")
    result = cast(Sessions, manager).revive("worker", expected_token=old.token)
    queue = Path(cast(Sessions, manager)._queue("worker"))
    assert _copies(queue, "teach-1") == [
        queue / "cancel/teach-1.json", queue / "failed/teach-1.json"], result
    assert _copies(queue, "future-1") == [queue / "cancel/future-1.json"], result
    # Waiting tombstones still refuse this edition, as they should.
    assert fake.submitted == [] and "cancel/" in str(result.get("queued_drain_error"))
    with pytest.raises(AgentDeliveryError, match="only the Rust edition"):
        cast(Sessions, manager).drain("worker")


def test_python_carry_judges_a_tombstone_against_both_queues(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Shapes a public revive can't reach in one queue. A processed
    # item doesn't carry, and neither does an ordinary acknowledged
    # failure, so judging the new queue alone would resurrect their
    # spent tombstones as unknown ones; a fresh supersede and a
    # delivered brief settle in the new queue itself. A copy that
    # already stood live there keeps the tombstone that stops it,
    # and an orphan an older build left in the new queue heals on
    # the rerun instead of standing beside the fresh carry.
    from agentctl import revive

    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    new_queue = Path(cast(Sessions, manager)._queue("worker"))
    delivery.enqueue(str(new_queue), "already here", message_id="live-1")
    _queue_doc(new_queue, "cancelled", "orphan-1", "set aside long ago",
               delivery_state="cancelled", cancel_reason="cancelled",
               cancelled_at=time.time())
    _tombstone(new_queue, "orphan-1")

    archive = tmp_path / "archive"
    old_queue = archive / "queue"
    _queue_doc(old_queue, "failed", "old-teach", "the old teaching",
               delivery_attempts=3,
               delivery_error="the paste may have been submitted",
               delivery_order={"kind": "barrier", "sequence": 0})
    _queue_doc(old_queue, "processed", "brief-1", "the delivered brief")
    _queue_doc(old_queue, "processed", "done-1", "delivered ordinary work")
    _queue_doc(old_queue, _ACKED, "old-failed", "an ordinary failure",
               delivery_attempts=3, delivery_error="it didn't land")
    _queue_doc(old_queue, "inbox", "live-1", "already here")
    for identifier in ("old-teach", "brief-1", "done-1", "old-failed",
                       "live-1", "future-1"):
        _tombstone(old_queue, identifier)
    revive._carry_over_queue(manager, "worker", archive, fresh=True,
                             orientation_id="teach-new", brief=("brief-1", 0))
    queue = new_queue
    assert _copies(queue, "old-teach") == [queue / "cancelled/old-teach.json"]
    assert _copies(queue, "brief-1") == [queue / "processed/brief-1.json"]
    assert _copies(queue, "done-1") == [] and _copies(queue, "old-failed") == []
    assert _copies(queue, "live-1") == [
        queue / "cancel/live-1.json", queue / "inbox/live-1.json"]
    assert _copies(queue, "future-1") == [queue / "cancel/future-1.json"]
    assert _copies(queue, "orphan-1") == [queue / "cancelled/orphan-1.json"]


def _stand_rename_journal(manager: object, old: str = "worker", new: str = "reviewer") -> None:
    sessions = cast(Sessions, manager)
    record = sessions.get(old)
    sessions._write_rename_journal({
        "schema": "agentctl-rename/v1", "token": record.token, "old": old,
        "new": new, "adapter": record.adapter, "pane_id": record.pane_id,
        "tab_id": record.tab_id, "terminal_id": record.terminal_id,
        "workspace_id": record.workspace_id, "journal_id": "0" * 32,
        "started_at": time.time(),
    })


def test_a_journal_hold_keeps_the_orders_escape_and_reaches_in_flight_work(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The journal used to win by erasure: work behind a failed
    # barrier lost the barrier, the cancel and the recheck from its
    # reason, and gained a promise that a drain would deliver it
    # once the rename finished. In-flight work kept a plain "a drain
    # is typing it now" with no journal anywhere. The Rust edition
    # pins these same words.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    queue = Path(manager._queue("worker"))

    def put(lane: str, identifier: str, **fields: object) -> None:
        (queue / lane).mkdir(mode=0o700, parents=True, exist_ok=True)
        document: dict[str, object] = {
            "id": identifier, "text": "work", "queued_at": 1_700_000_000.0,
            "delivery_attempts": 0}
        document.update(fields)
        delivery._atomic_json(str(queue / lane / f"{identifier}.json"), document)

    put("inbox", "old-1")
    put("failed", "teach-1", delivery_order={"kind": "barrier", "sequence": 0},
        delivery_error="possibly submitted", reached_target="unproven")
    # A live pane queue keeps its words byte for byte, since the
    # cross differential compares this receipt whole.
    assert manager.receipt("worker", "old-1")[0]["reason"] == (
        "held by delivery order: old-1 waits for barrier prompt teach-1 "
        "(sequence 0), which is filed failed and keeps holding the queue until "
        "an operator answers it; the Rust cancel verb always releases it, and a "
        "same-id resend rechecks arrival")
    _stand_rename_journal(manager)
    journal = ("rename of 'worker' to 'reviewer' is incomplete; rerun "
               "`agentctl rename worker reviewer`")
    # The name the directory hasn't reached yet can't answer from an
    # archive or call the agent unknown while the journal stands.
    with pytest.raises(AgentDeliveryError, match="cannot receipt prompt old-1 for reviewer"):
        manager.receipt("reviewer", "old-1")
    held, _code = manager.receipt("worker", "old-1")
    assert held["state"] == "held" and held["deadline"] is None
    assert held["reason"] == (
        f"{journal}; held by delivery order: old-1 waits for barrier prompt "
        "teach-1 (sequence 0), which is filed failed and keeps holding the "
        "queue until an operator answers it; the Rust cancel verb always "
        "releases it and works beside the journal, though an operation "
        "that's actually running may defer it, and a same-id resend rechecks "
        "arrival only once the journal completes")
    assert held["resend"] == (
        "no: it is held untyped until that completes, and the pending bound "
        "won't set it aside; its delivery order still holds it, and it needs "
        "an operator before a drain can type it; the reason names what's in "
        "the way")
    # The failed barrier itself: the Rust cancel is real beside the
    # journal, while a same-id resend still loads first and refuses.
    failed, code = manager.receipt("worker", "teach-1")
    assert code == 76 and failed["reason"] == f"{journal}; possibly submitted"
    assert failed["resend"] == (
        "not yet: whether it reached the target pane is unproven; once the "
        "journal completes, send it again under this same id, which rechecks "
        "arrival before requeueing, never under a new id; this barrier keeps "
        "holding its queue until an operator answers it; the Rust cancel verb "
        "always releases it and works beside the journal, though an operation "
        "that's actually running may defer it, and a same-id resend rechecks "
        "arrival only once the journal completes")
    # The release that cancel records, since this edition hasn't got it.
    _edit(queue / "failed" / "teach-1.json",
          delivery_order_released_at=time.time(),
          delivery_order_release_reason="the operator set it aside")

    # A malformed head: no drain delivers it under its order, ever.
    put("inbox", "bad-1", delivery_order={"kind": "barrier"})
    bad, _code = manager.receipt("worker", "bad-1")
    assert bad["resend"] == (
        "no: it is held untyped until that completes, and the pending bound "
        "won't set it aside; the next drain after that files its malformed "
        "delivery_order invalid rather than typing it, and the filing keeps "
        "holding the queue until an operator cancels it")
    behind, _code = manager.receipt("worker", "old-1")
    assert behind["reason"] == (
        f"{journal}; held by delivery order: old-1 waits for prompt bad-1, "
        "whose delivery_order is malformed")
    assert behind["resend"] == held["resend"]

    # In flight isn't held untyped: it's claimed and may have typed.
    put("inflight", "typing-1")
    put("inflight", "barrier-1", delivery_order={"kind": "barrier", "sequence": 1})
    for identifier in ("typing-1", "barrier-1"):
        receipt, code = manager.receipt("worker", identifier)
        assert code == 75 and receipt["state"] == "inflight", receipt
        assert receipt["reason"] == journal, receipt
        assert receipt["resend"] == (
            "no: it's already in flight, so it may have typed, and no new drain "
            "starts until that completes; the rerun or the drain after it "
            "settles this copy, so read the receipt again then"), receipt


def test_a_receipt_between_archive_and_publication_names_the_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The missing directory used to short-circuit to the archive
    # before any journal check, so work the rerun was about to carry
    # forward answered "yes, if still wanted: the recipient was
    # archived and this copy was never typed by a live drain" — an
    # invitation to duplicate it. A held document would invent the
    # prompt's existence instead, since the queue isn't under this
    # name, so the receipt refuses and names the rerun.
    from .test_agentctl_lifecycle import prepare_revive

    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    delivery.enqueue(str(queue), "carried work", message_id="old-1")
    real_publish = manager._publish_pinned_directory

    def crash_after_archival(*args: object, **kwargs: object) -> None:
        real_publish(*args, **kwargs)  # type: ignore[arg-type]
        raise AgentDeliveryError("injected crash after archival")

    monkeypatch.setattr(manager, "_publish_pinned_directory", crash_after_archival)
    with pytest.raises(AgentDeliveryError, match="injected crash"):
        manager.revive("worker", expected_token=old.token)
    monkeypatch.setattr(manager, "_publish_pinned_directory", real_publish)
    assert not (manager.registry / "agents" / "worker").exists()
    assert list((manager.registry / ".revives").glob("*.json"))
    for identifier in ("old-1", "nope-1"):
        with pytest.raises(AgentDeliveryError) as raised:
            manager.receipt("worker", identifier)
        assert f"cannot receipt prompt {identifier} for worker" in str(raised.value)
        assert "revive of 'worker' is incomplete" in str(raised.value)
        assert "an archived copy can't answer for it" in str(raised.value)
    # The rerun is what makes the archive the wrong answer: it
    # carries the queue forward, and the receipt answers live then.
    manager.revive("worker", expected_token=old.token)
    receipt, _code = manager.receipt("worker", "old-1")
    assert receipt.get("archived") is not True, receipt
    assert receipt["state"] in ("pending", "held", "delivered", "inflight"), receipt

    # A rename's missing name won't answer from an older archive
    # that reused it either.
    other, _fake = setup(tmp_path / "rename", monkeypatch)
    (tmp_path / "rename").mkdir(exist_ok=True)
    other.start("worker", cwd=str(tmp_path / "rename"))
    _queue_ordered(other, "worker", "old-1", "carried work")
    _record(other.registry, "reviewer", created_at=1.0,
            directory=other.registry / "archive" / "reviewer-old")
    delivery.enqueue(str(other.registry / "archive" / "reviewer-old" / "queue"),
                     "an earlier generation", message_id="old-1")
    _stand_rename_journal(other)
    with pytest.raises(AgentDeliveryError, match="cannot receipt prompt old-1 for reviewer"):
        other.receipt("reviewer", "old-1")


def _case(tmp_path: Path, label: str) -> Path:
    path = tmp_path / label
    path.mkdir(parents=True, exist_ok=True)
    return path


def _duplicate(queue: Path, lane: str, identifier: str = "teach-1") -> Path:
    directory = queue / lane
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = directory / f"{identifier}.json"
    path.write_bytes((queue / "failed" / f"{identifier}.json").read_bytes())
    return path


def test_recovery_and_proof_settle_every_duplicate_filing_copy(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # An untracked claim beside failed/ and an archive used to kill
    # every drain on the same refused destination, ordinary items
    # included. Recovery consolidates the set instead, and the
    # claim's stamps outrank a filing's proven non-arrival.
    manager, fake = setup(_case(tmp_path, "recover"), monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path / "recover")
    _duplicate(queue, _ACKED)
    _duplicate(queue, "inflight")
    _edit(queue / "inflight" / "teach-1.json", paste_written_at=2.0)
    result = manager.drain("worker")
    assert _copies(queue, "teach-1") == [queue / "failed" / "teach-1.json"], result
    assert manager.drain("worker").delivered == ()  # held, not dying

    queue = tmp_path / "ordinary" / "queue"
    delivery.enqueue(str(queue), "work", message_id="w-1")
    (queue / "failed").mkdir(mode=0o700, parents=True, exist_ok=True)
    (queue / "inflight").mkdir(mode=0o700, parents=True, exist_ok=True)
    document = json.loads((queue / "inbox" / "w-1.json").read_text())
    (queue / "inbox" / "w-1.json").unlink()
    filed = {**document, "reached_target": "proven_not", "reached_pane": "no",
             "delivery_error": "blocked: nothing was typed"}
    delivery._atomic_json(str(queue / "failed" / "w-1.json"), filed)
    delivery._atomic_json(str(queue / "inflight" / "w-1.json"),
                          {**document, "paste_written_at": 2.0})
    assert delivery._recover_inflight(str(queue / "inflight"), str(queue / "failed")) == ["w-1"]
    merged = json.loads((queue / "failed" / "w-1.json").read_text())
    assert merged["reached_target"] == "proven" and merged["possibly_submitted"] is True
    assert _copies(queue, "w-1") == [queue / "failed" / "w-1.json"]

    # The drain's proof scan judges the whole set before it rewrites
    # anything: it used to rewrite the archive as queued, drop its
    # possibly-submitted flag, and swallow the failure, so no later
    # scan would even try the barrier it left holding.
    manager, fake = setup(_case(tmp_path, "proof"), monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path / "proof", aged=True)
    _duplicate(queue, _ACKED)
    pane = manager.get("worker").pane_id
    assert pane is not None
    fake.transcripts.setdefault(pane, []).append("the teaching")
    monkeypatch.setattr(fake, "read_screen", fake.read_scrollback)
    result = manager.drain("worker")
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"], result
    assert "old-1" in result.delivered and fake.submitted == ["carried work"], result

    # A processed record beside a holding archive needs no transcript
    # look at all.
    manager, fake = setup(_case(tmp_path, "processed"), monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path / "processed")
    _duplicate(queue, _ACKED)
    os.replace(queue / "failed" / "teach-1.json", queue / "processed" / "teach-1.json")
    result = manager.drain("worker")
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"], result
    assert fake.submitted == ["carried work"], result


def test_two_archives_requeue_as_one_and_a_conflict_refuses_unwritten(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(_case(tmp_path, "requeue"), monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path / "requeue")
    for lane in (_ACKED, "failed-archive-2026-12-17"):
        path = _duplicate(queue, lane)
        _edit(path, delivery_attempts=1, tui_delivery_attempts=1,
              delivery_error="blocked", reached_target="proven_not",
              reached_pane="no", typing_began=False)
    (queue / "failed" / "teach-1.json").unlink()
    found = delivery.existing_id(str(queue), "teach-1")
    assert found is not None and found[0] == "failed"
    delivery.requeue_failed_id(str(queue), "teach-1", found[2])
    assert _copies(queue, "teach-1") == [queue / "inbox" / "teach-1.json"]
    assert manager.drain("worker").delivered == ("teach-1", "old-1")

    # Copies that aren't one prompt refuse by name, with nothing
    # rewritten: a later scan can try the archive once an operator
    # has settled the pair.
    manager, fake = setup(_case(tmp_path, "conflict"), monkeypatch)
    queue = _failed_teaching(manager, fake, monkeypatch, tmp_path / "conflict")
    archive = _duplicate(queue, _ACKED)
    _edit(archive, text="a different prompt")
    pane = manager.get("worker").pane_id
    assert pane is not None
    fake.transcripts.setdefault(pane, []).append("the teaching")
    with pytest.raises(AgentDeliveryError, match="disagree on text"):
        manager.drain("worker")
    stored = json.loads(archive.read_text())
    assert stored["possibly_submitted"] is True and "transcript_proof" not in stored
    assert not (queue / "processed" / "teach-1.json").exists()
    # Proven non-arrival heals a pending copy instead, since that's
    # the remedy the drain's hold named; a cancelled copy still
    # refuses by name.
    _queue_ordered(manager, "worker", "w-1", "work")
    delivery._atomic_json(str(queue / "failed" / "w-1.json"),
                          json.loads((queue / "inbox" / "w-1.json").read_text()))
    delivery.requeue_failed_id(str(queue), "w-1", str(queue / "failed" / "w-1.json"))
    assert _copies(queue, "w-1") == [queue / "inbox" / "w-1.json"]
    _queue_doc(queue, "failed", "c-1", "set aside", delivery_error="blocked")
    _queue_doc(queue, "cancelled", "c-1", "set aside", cancel_reason="cancelled")
    with pytest.raises(AgentDeliveryError, match="outside its failed filings"):
        delivery.requeue_failed_id(str(queue), "c-1", str(queue / "failed" / "c-1.json"))


def test_receipts_ask_the_settled_barrier_question_expiry_asks(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Legacy unstamped work, settled by a tombstone alone: a tombstone
    # carries no text, so this edition's scan used to skip every one
    # and its receipt promised a bound expiry would rescue.
    queue = tmp_path / "queue"
    delivery.enqueue(str(queue), "carried work", message_id="legacy")
    delivery.enqueue(str(queue), "later work", message_id="later")
    _edit(queue / "inbox" / "legacy.json", queued_at=1000.0)
    _edit(queue / "inbox" / "later.json", queued_at=6000.0)
    (queue / "failed").mkdir(mode=0o700, exist_ok=True)
    (queue / "cancel").mkdir(mode=0o700, exist_ok=True)
    delivery._atomic_json(str(queue / "failed" / "teach-1.json"), {
        "id": "teach-1", "text": "the teaching", "queued_at": 900.0,
        "delivery_attempts": 3, "possibly_submitted": True,
        "delivery_error": "out_of_attempts: it will not be retried",
        "reached_target": "unproven",
        "delivery_order": {"kind": "barrier", "sequence": 0}})
    delivery._atomic_json(str(queue / "cancel" / "teach-1.json"), {
        "id": "teach-1", "reason": "not wanted", "cancelled_at": 5000.0})
    assert delivery.receipt_document(str(queue), "legacy")[0]["deadline"] is None
    assert isinstance(delivery.receipt_document(str(queue), "later")[0]["deadline"], float)
    # Expiry agrees, which is the point of sharing the question.
    assert delivery.expire_pending(str(queue), 60.0, 100000.0) == ["later"]
    assert (queue / "inbox" / "legacy.json").exists()

    # The exemption doesn't end at the claim, stamped or legacy, and
    # an attempt-bound filing's resend can prove arrival and no more.
    (queue / "inflight").mkdir(mode=0o700, exist_ok=True)
    for identifier, queued_at, stamped in (("claimed-stamped", 6000.0, True),
                                           ("claimed-legacy", 1000.0, False),
                                           ("claimed-later", 6000.0, False)):
        document: dict[str, object] = {
            "id": identifier, "text": "work", "queued_at": queued_at}
        if stamped:
            document["delivery_order_held_at"] = 6500.0
        delivery._atomic_json(str(queue / "inflight" / f"{identifier}.json"), document)
    assert delivery.receipt_document(str(queue), "claimed-stamped")[0]["deadline"] is None
    assert delivery.receipt_document(str(queue), "claimed-legacy")[0]["deadline"] is None
    assert isinstance(
        delivery.receipt_document(str(queue), "claimed-later")[0]["deadline"], float)
    resend = str(delivery.receipt_document(str(queue), "teach-1")[0]["resend"])
    assert "never requeue it" in resend, resend

    # A journal hold follows the same answer, so it can't promise
    # legacy work an ending the queue reader refuses.
    manager, _fake = setup(_case(tmp_path, "journal"), monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _queue_ordered(manager, "worker", "old-1", "carried work")
    live = Path(cast(Sessions, manager)._queue("worker"))
    _edit(live / "inbox" / "old-1.json", queued_at=1000.0)
    (live / "processed").mkdir(mode=0o700, exist_ok=True)
    delivery._atomic_json(str(live / "processed" / "teach-1.json"), {
        "id": "teach-1", "text": "the teaching", "queued_at": 900.0,
        "confirmed_at": 5000.0,
        "delivery_order": {"kind": "barrier", "sequence": 0}})
    record = manager.get("worker")
    manager._write_rename_journal({
        "schema": "agentctl-rename/v1", "token": record.token, "old": "worker",
        "new": "reviewer", "adapter": record.adapter, "pane_id": record.pane_id,
        "tab_id": record.tab_id, "terminal_id": record.terminal_id,
        "workspace_id": record.workspace_id, "journal_id": "0" * 32,
        "started_at": time.time()})
    held = manager.receipt("worker", "old-1")[0]
    assert held["deadline"] is None, held
    assert "pending bound won't set it aside" in str(held["resend"]), held


def test_consolidation_stamps_held_work_and_journal_attempt_bound_waits(
        tmp_path: Path) -> None:
    # A same-id resend settling stale copies beside an older
    # processed record runs no drain first, and this edition
    # doesn't settle a failed barrier's tombstone in general. The
    # tombstone or cancelled copy is still the artifact that
    # rescues the work it held, so the consolidation stamps that
    # work before it takes the artifact away.
    for label in ("tombstone", "cancelled"):
        queue = _case(tmp_path, label) / "queue"
        for lane in ("inbox", "processed", _ACKED, "cancel", "cancelled"):
            (queue / lane).mkdir(mode=0o700, parents=True, exist_ok=True)
        teach: dict[str, object] = {
            "id": "teach-1", "text": "the teaching", "queued_at": 1000.0,
            "delivery_attempts": 3, "possibly_submitted": True,
            "delivery_error": "out_of_attempts: it will not be retried",
            "reached_target": "unproven",
            "delivery_order": {"kind": "barrier", "sequence": 0}}
        delivery._atomic_json(str(queue / "processed" / "teach-1.json"),
                              {**teach, "confirmed_at": 2000.0})
        delivery._atomic_json(str(queue / _ACKED / "teach-1.json"), teach)
        if label == "tombstone":
            delivery._atomic_json(str(queue / "cancel" / "teach-1.json"), {
                "id": "teach-1", "reason": "lifted", "cancelled_at": 4000.0})
            # The attempt-bound advice waits for a journal, as the
            # ordinary recheck sentences do.
            bound = _case(tmp_path, "bound") / "queue"
            (bound / "failed").mkdir(mode=0o700, parents=True, exist_ok=True)
            delivery._atomic_json(str(bound / "failed" / "bound-1.json"),
                                  {**teach, "id": "bound-1"})
            resend = str(delivery.receipt_document(
                str(bound), "bound-1", context="journal")[0]["resend"])
            assert "once the journal completes" in resend, resend
            assert "never requeue it" in resend, resend
        else:
            delivery._atomic_json(str(queue / "cancelled" / "teach-1.json"),
                                  {**teach, "cancelled_at": 4000.0})
        for identifier, at in (("older", 3000.0), ("later", 5000.0)):
            delivery._atomic_json(str(queue / "inbox" / f"{identifier}.json"), {
                "id": identifier, "text": "work", "queued_at": at})
        assert delivery._settle_processed_copies(str(queue), "teach-1")
        older = json.loads((queue / "inbox" / "older.json").read_text())
        later = json.loads((queue / "inbox" / "later.json").read_text())
        assert isinstance(older.get("delivery_order_held_at"), float), older
        assert "delivery_order_held_at" not in later, later
        assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]
        assert not (queue / "cancel" / "teach-1.json").exists()


_BARRIER = {"kind": "barrier", "sequence": 0}


def _worker(tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
            label: str) -> tuple[ManagedAgents, FakeManagedClient, Path]:
    manager, fake = setup(_case(tmp_path, label), monkeypatch)
    manager.start("worker", cwd=str(tmp_path / label))
    return manager, fake, Path(manager._queue("worker"))


def _older(queue: Path, *, queued_at: float | None = None) -> None:
    _queue_doc(queue, "inbox", "old-1", "carried work",
               queued_at=time.time() - 3600 if queued_at is None else queued_at)


def test_a_drain_judges_every_duplicate_copy_at_the_claim(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A pending copy beside work that's already typed typed it
    # again: the proof scan looked at failed barriers alone and the
    # gate let the pending head through beside its own filing. The
    # claim now judges the whole set, in both editions.
    for label, order in (("proc-barrier", _BARRIER), ("proc-ordinary", None)):
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        extra: dict[str, object] = {"delivery_order": order} if order else {}
        _older(queue)
        _queue_doc(queue, "inbox", "teach-1", "the teaching", **extra)
        _queue_doc(queue, "processed", "teach-1", "the teaching",
                   confirmed_at=time.time(), **extra)
        result = manager.drain("worker")
        assert fake.submitted == ["carried work"], (label, result)
        assert "teach-1" in result.delivered and "old-1" in result.delivered, result
        assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]

    # A released failed barrier beside a processed record needs no
    # readable target and no cancel: the drain-start scan settles it.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "proc-released")
    _older(queue)
    _queue_doc(queue, _ACKED, "teach-1", "the teaching", delivery_order=_BARRIER,
               delivery_order_released_at=time.time(), possibly_submitted=True)
    _queue_doc(queue, "processed", "teach-1", "the teaching",
               delivery_order=_BARRIER, confirmed_at=time.time())
    result = manager.drain("worker")
    assert fake.submitted == ["carried work"] and "teach-1" in result.delivered, result
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]

    # This edition has no repend, so a tracked claim beside its
    # filing files with the filing and the barrier keeps holding.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "tracked-claim")
    _older(queue)
    _queue_doc(queue, "inflight", "teach-1", "the teaching", delivery_order=_BARRIER,
               paste_tracking=True, inflight_from="inbox", possibly_submitted=True)
    _queue_doc(queue, "failed", "teach-1", "the teaching", delivery_order=_BARRIER,
               delivery_error="the paste may have been submitted",
               possibly_submitted=True, paste_written_at=2.0)
    result = manager.drain("worker")
    assert fake.submitted == [] and result.delivered == (), result
    assert _copies(queue, "teach-1") == [queue / "failed" / "teach-1.json"]
    assert (queue / "inbox" / "old-1.json").exists()

    # Ordinary work passes an ordinary duplicate hold, and the
    # result names the hold rather than reading delivered. An unsafe
    # archive holds the same way, in this edition's exact words.
    for label, lane in (("pend-failed", "failed"), ("pend-unsafe", _ACKED)):
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        _older(queue)
        _queue_doc(queue, "inbox", "teach-1", "the teaching")
        _queue_doc(queue, lane, "teach-1", "the teaching", possibly_submitted=True,
                   paste_written_at=2.0, delivery_error="it may have been submitted",
                   reached_target="unproven", reached_pane="yes")
        result = manager.drain("worker")
        assert fake.submitted == ["carried work"], (label, result)
        assert result.pending == ("teach-1",) and result.outcome == "pending", result
        assert result.blocked == (
            f"held by duplicate queue copies: teach-1 also stands filed failed "
            f"({queue / lane / 'teach-1.json'}), so this drain won't type its "
            "pending copy; resend under the same id to recheck arrival, or "
            "cancel it with the Rust edition's cancel verb"), result

    # A safe ordinary archive doesn't bar the pending copy, and
    # delivery consolidation removes the archive when it types.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "safe-archive")
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    _queue_doc(queue, _ACKED, "teach-1", "the teaching",
               delivery_error="blocked: nothing was typed",
               reached_target="proven_not", reached_pane="no")
    result = manager.drain("worker")
    assert fake.submitted == ["the teaching"], result
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]
    stored = json.loads((queue / "processed" / "teach-1.json").read_text())
    assert "reached_target" not in stored, stored  # no filing stamps imported


def test_a_duplicate_hold_names_a_claim_and_a_cancel_still_escapes(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A live claim holds its pending copy without erroring the drain.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "pend-inflight")
    _older(queue)
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    _queue_doc(queue, "inflight", "teach-1", "the teaching", possibly_submitted=True)
    owner = delivery._take_claim_lock(str(queue / "inflight"), "teach-1.json")
    assert owner is not None
    try:
        result = manager.drain("worker")
    finally:
        os.close(owner)
    assert fake.submitted == ["carried work"] and result.outcome == "pending", result
    assert result.blocked == (
        f"held by duplicate queue copies: teach-1 also stands in flight "
        f"({queue / 'inflight' / 'teach-1.json'}), so this drain won't type its "
        "pending copy; wait for that claim to settle, then drain again"), result

    # A cancelled copy is the escape beside a filing, barrier
    # included: the pending copy goes aside and the backlog types.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "cancel-escape")
    _older(queue)
    _queue_doc(queue, "inbox", "teach-1", "the teaching", delivery_order=_BARRIER)
    _queue_doc(queue, "failed", "teach-1", "the teaching", delivery_order=_BARRIER,
               possibly_submitted=True, reached_target="unproven")
    _queue_doc(queue, "cancelled", "teach-1", "the teaching",
               delivery_order=_BARRIER, cancel_reason="cancelled",
               cancel_detail="not wanted", cancelled_at=time.time())
    result = manager.drain("worker")
    assert fake.submitted == ["carried work"], result
    assert "teach-1" in result.cancelled, result
    assert not (queue / "inbox" / "teach-1.json").exists()

    # The lock drops during readiness, so a filing that lands there
    # still stops the claim on the reloaded item.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "readiness-race")
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    landed: list[bool] = []

    def landing_read(*_args: object, **_kwargs: object) -> str:
        if not landed:
            landed.append(True)
            _queue_doc(queue, "failed", "teach-1", "the teaching",
                       possibly_submitted=True, reached_target="unproven")
        return _WORKING

    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    monkeypatch.setattr(fake, "read", landing_read)
    result = manager.drain("worker", ready_timeout=30.0)
    assert fake.submitted == [] and result.pending == ("teach-1",), result
    assert result.blocked is not None and "duplicate queue copies" in result.blocked

    # A torn or disagreeing duplicate errors by name, bytes intact,
    # rather than quarantining one side of the set.
    for label, other in (("disagree", "a different prompt"), ("torn", None)):
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        _queue_doc(queue, "inbox", "teach-1", "the teaching")
        if other is None:
            (queue / "failed").mkdir(mode=0o700, parents=True, exist_ok=True)
            (queue / "failed" / "teach-1.json").write_text("{torn", encoding="utf-8")
        else:
            _queue_doc(queue, "failed", "teach-1", other, possibly_submitted=True)
        before = {path: path.read_bytes() for path in _copies(queue, "teach-1")}
        with pytest.raises(AgentDeliveryError):
            manager.drain("worker")
        assert fake.submitted == []
        assert {path: path.read_bytes() for path in _copies(queue, "teach-1")} == before


def test_expiry_never_relabels_a_duplicate_and_canonicalizes_two_lanes(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # An aged pending copy of typed or filed work isn't expired:
    # the processed record settles one for the drain to count, and
    # the filing holds the other for the claim to name.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "aged")
    aged = time.time() - 7 * 3600
    _queue_doc(queue, "inbox", "done-1", "typed already", queued_at=aged)
    _queue_doc(queue, "processed", "done-1", "typed already",
               queued_at=aged, confirmed_at=aged + 10)
    _queue_doc(queue, "inbox", "filed-1", "may be typed", queued_at=aged)
    _queue_doc(queue, "failed", "filed-1", "may be typed", queued_at=aged,
               possibly_submitted=True, reached_target="unproven")
    _queue_doc(queue, "inbox", "old-1", "carried work", queued_at=aged)
    result = manager.drain("worker")
    assert "done-1" in result.delivered and "done-1" not in result.cancelled, result
    assert _copies(queue, "done-1") == [queue / "processed" / "done-1.json"]
    assert (queue / "inbox" / "filed-1.json").exists()
    assert not (queue / "cancelled" / "filed-1.json").exists()
    assert result.blocked is not None and "filed-1 also stands filed" in result.blocked

    # Two pending lanes face the bound as one canonical copy, and an
    # ordering item that merges in a deadline is skipped for the
    # claim to refuse rather than settled either way.
    plain = tmp_path / "two-lanes"
    for lane in ("inbox", "inbox.v2"):
        _queue_doc(plain, lane, "w-1", "work", queued_at=0.0)
    assert delivery.expire_pending(str(plain), 60.0, 100000.0) == ["w-1"]
    assert _copies(plain, "w-1") == [plain / "cancelled" / "w-1.json"]
    _queue_doc(plain, "inbox", "teach-1", "the teaching", queued_at=0.0,
               delivery_order=_BARRIER)
    _queue_doc(plain, "inbox.v2", "teach-1", "the teaching", queued_at=0.0,
               not_after=1000)
    assert delivery.expire_pending(str(plain), 60.0, 100000.0) == []
    assert len(_copies(plain, "teach-1")) == 2
    with pytest.raises(AgentDeliveryError, match="only the Rust edition"):
        delivery._judge_pending_copies(str(plain), "teach-1")


def test_expiry_keeps_a_clear_copy_carrying_any_typing_evidence(tmp_path: Path) -> None:
    # The clear-copy path sent an aged duplicate through a four-field
    # test that missed most of the stamps Rust reads, so a pending copy
    # beside a safe archive ended "never typed" on the strength of the
    # archive alone. That cancelled detail is what tells a sender a
    # fresh send is safe, so every stamp has to bar it on its own.
    evidence: tuple[tuple[str, object], ...] = (
        ("possibly_submitted", True), ("typing_began", True),
        ("paste_started_at", 2.0), ("paste_written_at", 2.0),
        ("key_sent_at", 2.0), ("prompt_written_at", 2.0),
        ("stranded_at", 2.0), ("second_enter_at", 2.0),
        ("typed_as", "the teaching"), ("paste_label", "[Pasted text]"),
    )
    cases: tuple[tuple[str, dict[str, object]], ...] = (
        *((key, {key: value}) for key, value in evidence),
        ("flag-and-paste", {"possibly_submitted": True, "paste_written_at": 2.0}),
        ("own-deadline", {"possibly_submitted": True, "not_after": 1000}),
        ("lone-flag", {"possibly_submitted": True}),
        ("clean", {}))
    for label, fields in cases:
        queue = tmp_path / label
        _queue_doc(queue, "inbox", "teach-1", "the teaching", queued_at=0.0, **fields)
        if label != "lone-flag":
            _queue_doc(queue, _ACKED, "teach-1", "the teaching", queued_at=0.0,
                       delivery_error="blocked: nothing was typed",
                       reached_target="proven_not", reached_pane="no")
        expired = delivery.expire_pending(str(queue), 60.0, 100000.0)
        if label == "clean":
            assert expired == ["teach-1"], label
            assert not (queue / "inbox/teach-1.json").exists()
        else:
            assert expired == [], label
            assert (queue / "inbox/teach-1.json").exists(), label
            assert not (queue / "cancelled/teach-1.json").exists(), label


def test_the_attempt_bound_is_judged_again_on_the_reloaded_item(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The lock drops during readiness, so a copy can merge a spent
    # attempt count in while the pane frees. Rust typed that prompt;
    # this edition left it pending and still read delivered. Both now
    # answer as the same document standing at its own turn would.
    def racing(label: str, edit: Callable[[Path], None], *, barrier: bool = False,
               **options: object) -> tuple[FakeManagedClient, Path, delivery.QueueResult]:
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        extra: dict[str, object] = {"delivery_order": _BARRIER} if barrier else {}
        _queue_doc(queue, "inbox", "teach-1", "the teaching",
                   queued_at=time.time() - 120, **extra)
        _queue_doc(queue, "inbox", "later-1", "later work")
        landed: list[bool] = []

        def landing_read(*_args: object, **_kwargs: object) -> str:
            if not landed:
                landed.append(True)
                edit(queue)
            return _WORKING

        fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
        monkeypatch.setattr(fake, "read", landing_read)
        return fake, queue, manager.drain("worker", ready_timeout=30.0, **options)

    def spent(queue: Path, attempts: object = 99, *, archive: bool = False) -> None:
        _edit(queue / "inbox/teach-1.json", delivery_attempts=attempts,
              tui_delivery_attempts=attempts)
        if archive:
            _queue_doc(queue, _ACKED, "teach-1", "the teaching",
                       delivery_error="blocked: nothing was typed",
                       reached_target="proven_not", reached_pane="no")

    # At the queue's own bound the prompt files possibly submitted,
    # safe archive and all, and the work behind it goes on.
    fake, queue, result = racing("race-attempts", lambda q: spent(q, archive=True))
    assert fake.submitted == ["later work"], result
    assert result.quarantined == ("teach-1",) and result.delivered == ("later-1",), result
    assert result.outcome == "possibly_submitted" and result.blocked is None, result
    assert _copies(queue, "teach-1") == [queue / "failed/teach-1.json"]
    filed = json.loads((queue / "failed/teach-1.json").read_text())
    assert filed["delivery_error"] == (
        "out_of_attempts: message teach-1 reached the maximum delivery-attempt "
        "count (99 >= 3); it will not be retried"), filed
    assert filed["possibly_submitted"] is True and filed["delivery_attempts"] == 99

    # A caller's smaller budget keeps it pending and stops the drain,
    # with the blocked reason saying so rather than reading delivered.
    fake, queue, result = racing("race-budget", lambda q: spent(q, 2), max_attempts=2)
    assert fake.submitted == [], result
    assert result.pending == ("later-1", "teach-1"), result
    assert result.outcome == "pending", result
    assert result.blocked == (
        "message teach-1 reached the maximum delivery-attempt count (2 >= 2); "
        "retained pending"), result
    standing = json.loads((queue / "inbox/teach-1.json").read_text())
    assert standing["delivery_state"] == "pending"
    assert standing["delivery_error"] == result.blocked

    # Behind a barrier the work doesn't go on: the filing ranks beside
    # the pending barriers, exactly as one filed at its turn does.
    fake, queue, result = racing("race-barrier", spent, barrier=True)
    assert fake.submitted == [], result
    assert _copies(queue, "teach-1") == [queue / "failed/teach-1.json"]
    assert result.pending == ("later-1",) and result.outcome == "pending", result
    assert "held by delivery order: later-1 waits for barrier prompt teach-1" in str(
        result.blocked), result

    # A count that isn't a count quarantines the raw bytes, as at the
    # turn; re-deriving it can't leave the prompt pending in silence.
    fake, queue, result = racing("race-invalid", lambda q: spent(q, "many"))
    assert fake.submitted == ["later work"], result
    assert result.quarantined == ("teach-1",), result
    assert _copies(queue, "teach-1") == [queue / "failed/teach-1.json"]
    sidecar = json.loads((queue / "failed/teach-1.json.error").read_text())
    assert sidecar["outcome"] == "invalid_message", sidecar
    assert "invalid nonnegative integer delivery_attempts" in sidecar["error"]

    # A deadline a hand edit landed during the wait wins over the
    # bound, as Rust's `set_aside_reason` has it. This edition asked
    # `_retired` alone here, so a spent copy filed possibly submitted
    # where Rust set it aside expired, and a clear copy typed a
    # prompt whose writer had already said it was too late for it.
    # The same documents standing at selection get the same answer
    # below, which is what makes this a shared judgement rather than
    # a race-only repair.
    expired_cases: tuple[tuple[str, dict[str, object], dict[str, object], bool], ...] = (
        ("race-expired-spent", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                                "not_after": 1000}, {}, False),
        ("race-expired-clear", {"not_after": 1000}, {}, False),
        ("race-invalid-spent", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                                "not_after": "soon"}, {}, False),
        ("race-invalid-clear", {"not_after": []}, {}, False),
        # Under a caller's smaller budget the deadline still wins, so
        # the drain goes on rather than stopping pending.
        ("race-expired-budget", {"delivery_attempts": 2, "tui_delivery_attempts": 2,
                                 "not_after": 1000}, {"max_attempts": 2}, False),
        # A barrier set aside this way holds nothing behind it, where
        # one filed at the bound above goes on holding.
        ("race-expired-barrier", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                                  "not_after": 1000}, {}, True),
    )
    for label, fields, options, barrier in expired_cases:
        def landing(q: Path, edit: dict[str, object] = fields) -> None:
            _edit(q / "inbox/teach-1.json", **edit)

        fake, queue, result = racing(label, landing, barrier=barrier, **options)
        assert fake.submitted == ["later work"], (label, result)
        assert result.cancelled == ("teach-1",) and result.quarantined == (), (label, result)
        assert result.delivered == ("later-1",) and result.pending == (), (label, result)
        assert result.outcome == "delivered" and result.blocked is None, (label, result)
        assert _copies(queue, "teach-1") == [queue / "cancelled/teach-1.json"], label
        aside = json.loads((queue / "cancelled/teach-1.json").read_text())
        assert aside["delivery_state"] == "cancelled", (label, aside)
        assert aside["cancel_reason"] == "expired", (label, aside)
        if fields["not_after"] == 1000:
            detail = str(aside["cancel_detail"])
            assert detail.startswith("not_after 1000 passed at "), (label, aside)
            assert detail.removeprefix("not_after 1000 passed at ").isdigit(), (label, aside)
        else:
            assert aside["cancel_detail"] == (
                'invalid not_after "soon"' if fields["not_after"] == "soon"
                else "invalid not_after []"), (label, aside)
        # Nothing typed it, so neither the at-most-once stamps nor a
        # transcript baseline rides into the record Rust writes.
        assert "possibly_submitted" not in aside, (label, aside)
        assert "transcript_baseline" not in aside, (label, aside)
        assert aside.get("delivery_attempts", 0) == fields.get("delivery_attempts", 0)

    # A deadline that hasn't passed, and a null one, are no reason to
    # set anything aside: both copies type in their order.
    for label, not_after in (("race-future", int((time.time() + 3600) * 1000)),
                             ("race-null", None)):
        def timely(q: Path, value: object = not_after) -> None:
            _edit(q / "inbox/teach-1.json", not_after=value)

        fake, queue, result = racing(label, timely)
        assert fake.submitted == ["the teaching", "later work"], (label, result)
        assert result.cancelled == () and result.outcome == "delivered", (label, result)
        assert _copies(queue, "teach-1") == [queue / "processed/teach-1.json"], label

    # Standing at selection, the same documents get the same
    # answer, as Rust gives them. A clean copy ends in the managed
    # drain's expiry pass and a copy carrying typing evidence, which
    # that pass must skip, ends at its own turn before the gate; both
    # say expired in the one set-aside reading's words. Only a future
    # `not_after` in `inbox/` still refuses the queue whole, since
    # writers put a real deadline in `inbox.v2/`.
    standing_cases: tuple[tuple[str, dict[str, object], dict[str, object]], ...] = (
        ("standing-spent", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                            "not_after": 1000}, {}),
        ("standing-clear", {"not_after": 1000}, {}),
        ("standing-invalid", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                              "not_after": "soon"}, {}),
        ("standing-invalid-clear", {"not_after": []}, {}),
        ("standing-typed", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                            "not_after": 1000, "possibly_submitted": True,
                            "paste_written_at": 2.0}, {}),
        ("standing-barrier", {"delivery_attempts": 99, "tui_delivery_attempts": 99,
                              "not_after": 1000, "possibly_submitted": True,
                              "delivery_order": _BARRIER}, {}),
        ("standing-budget", {"delivery_attempts": 2, "tui_delivery_attempts": 2,
                             "not_after": 1000, "possibly_submitted": True},
         {"max_attempts": 2}),
    )
    for label, fields, options in standing_cases:
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        _queue_doc(queue, "inbox", "teach-1", "the teaching",
                   queued_at=time.time() - 120, **fields)
        _queue_doc(queue, "inbox", "later-1", "later work")
        result = manager.drain("worker", **options)
        assert fake.submitted == ["later work"], (label, result)
        assert result.cancelled == ("teach-1",) and result.quarantined == (), (label, result)
        assert result.delivered == ("later-1",) and result.pending == (), (label, result)
        assert result.outcome == "delivered" and result.blocked is None, (label, result)
        assert _copies(queue, "teach-1") == [queue / "cancelled/teach-1.json"], label
        aside = json.loads((queue / "cancelled/teach-1.json").read_text())
        assert aside["cancel_reason"] == "expired", (label, aside)
        if fields["not_after"] == 1000:
            detail = str(aside["cancel_detail"])
            assert detail.startswith("not_after 1000 passed at "), (label, aside)
            assert detail.removeprefix("not_after 1000 passed at ").isdigit(), (label, aside)
        else:
            assert aside["cancel_detail"] == (
                'invalid not_after "soon"' if fields["not_after"] == "soon"
                else "invalid not_after []"), (label, aside)
        assert "possibly_submitted" not in aside, (label, aside)

    # A gate doesn't keep an expired typed copy pending either: the
    # turn asks the set-aside reading before it, as Rust does, so the
    # filing that would have held it holds only the work behind it.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "standing-held")
    _queue_doc(queue, "failed", "bar-1", "a filing", queued_at=time.time() - 3600,
               delivery_order=_BARRIER, possibly_submitted=True,
               delivery_error="the paste may have been submitted")
    _queue_doc(queue, "inbox", "teach-1", "the teaching", queued_at=time.time() - 120,
               not_after=1000, possibly_submitted=True)
    result = manager.drain("worker")
    assert fake.submitted == [] and result.cancelled == ("teach-1",), result
    assert _copies(queue, "teach-1") == [queue / "cancelled/teach-1.json"]

    # Null is no deadline standing either, and a future hand edit
    # is the one shape selection still refuses, byte for byte.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "standing-null")
    _queue_doc(queue, "inbox", "teach-1", "the teaching", not_after=None)
    assert manager.drain("worker").delivered == ("teach-1",)
    assert fake.submitted == ["the teaching"]
    manager, fake, queue = _worker(tmp_path, monkeypatch, "standing-future")
    _queue_doc(queue, "inbox", "teach-1", "the teaching",
               not_after=int((time.time() + 3600) * 1000))
    _queue_doc(queue, "inbox", "later-1", "later work")
    before = {path.name: path.read_bytes() for path in (queue / "inbox").glob("*.json")}
    with pytest.raises(AgentDeliveryError, match="which carries not_after"):
        manager.drain("worker")
    assert fake.submitted == []
    assert {path.name: path.read_bytes()
            for path in (queue / "inbox").glob("*.json")} == before


def test_the_set_aside_reason_reads_a_deadline_as_rust_does(tmp_path: Path) -> None:
    # The queue crate's table, in its words: retirement outranks a
    # deadline, a null or future one is no deadline, equality has
    # passed, and anything that isn't whole unsigned milliseconds
    # expires as invalid rather than typing on a guess.
    queue = tmp_path / "queue"
    queue.mkdir(mode=0o700)
    reason = delivery._set_aside_reason
    assert reason(str(queue), "teach-1.json", {}, 1000) is None
    assert reason(str(queue), "teach-1.json", {"not_after": None}, 2**64 - 1) is None
    assert reason(str(queue), "teach-1.json", {"not_after": 1001}, 1000) is None
    assert reason(str(queue), "teach-1.json", {"not_after": 1000}, 1000) == (
        "expired", "not_after 1000 passed at 1000")
    for value, shown in (("soon", '"soon"'), (-1, "-1"), (1.5, "1.5"), (1000.0, "1000.0"),
                         (True, "true"), ([], "[]"), ({"b": 1, "a": 2}, '{"a":2,"b":1}')):
        assert reason(str(queue), "teach-1.json", {"not_after": value}, 1000) == (
            "expired", f"invalid not_after {shown}"), value
    # Past u64 isn't a deadline serde could have read either.
    past = reason(str(queue), "teach-1.json", {"not_after": 2**64}, 1000)
    assert past is not None and past[0] == "expired" and past[1].startswith(
        "invalid not_after "), past
    # A tombstone keeps its own words, a torn one says nothing, and
    # the cancelled copy outranks both the tombstone and the deadline.
    _tombstone(queue, "teach-1", reason="go without it")
    assert reason(str(queue), "teach-1.json", {"not_after": 1000}, 2000) == (
        "cancelled", "go without it")
    (queue / "cancel/torn-1.json").write_text("{torn", encoding="utf-8")
    assert reason(str(queue), "torn-1.json", {"not_after": 1000}, 2000) == ("cancelled", "")
    _queue_doc(queue, "cancelled", "teach-1", "the teaching",
               cancel_reason="cancelled", cancel_detail="go without it")
    assert reason(str(queue), "teach-1.json", {"not_after": 1000}, 2000) == (
        "cancelled", "already retired")
    # Expiry asks the same reading, invalid included, so a managed
    # drain doesn't spell a standing prompt a second way.
    for label, value, detail in (("past", 1000, "not_after 1000 passed at 100000000"),
                                 ("invalid", "soon", 'invalid not_after "soon"'),
                                 ("float", 1000.0, "invalid not_after 1000.0")):
        aged = tmp_path / f"expiry-{label}"
        _queue_doc(aged, "inbox", "w-1", "work", queued_at=99999.0, not_after=value)
        assert delivery.expire_pending(str(aged), 60.0, 100000.0) == ["w-1"], label
        aside = json.loads((aged / "cancelled/w-1.json").read_text())
        assert aside["cancel_reason"] == "expired", (label, aside)
        assert aside["cancel_detail"] == detail, (label, aside)


def test_a_retirement_keeps_its_reason_and_a_damaged_deadline_quarantines(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A tombstone alone makes the copy judgment answer retired, and
    # both drain sites used to hardcode "already retired" over the
    # operator's words, while the reading that keeps them went
    # unasked. A damaged deadline was worse: this edition's reader
    # accepts a lone surrogate and deep nesting where serde refuses
    # the document, so the drain raised out of expiry or the atomic
    # write. Rust's order answers all of it, and a deadline that
    # passes during typing ends expired rather than filing at the
    # permanent-block bound.
    def racing(label: str, *, edit: Callable[[Path], None] | None = None,
               baseline: Callable[[Path], None] | None = None,
               deliver: Callable[[Path], None] | None = None,
               screen: Callable[[Path], str] | None = None,
               clock: list[int] | None = None,
               claim: bool = False,
               ) -> tuple[FakeManagedClient, Path, delivery.QueueResult]:
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        _queue_doc(queue, "inbox", "teach-1", "the teaching",
                   queued_at=time.time() - 120)
        _queue_doc(queue, "inbox", "later-1", "later work")
        landed: list[bool] = []
        descriptor: int | None = None
        with monkeypatch.context() as patch:
            def landing_read(*_args: object, **_kwargs: object) -> str:
                if not landed:
                    landed.append(True)
                    if edit is not None:
                        edit(queue)
                return _WORKING

            fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
            patch.setattr(fake, "read", landing_read)
            if clock is not None:
                patch.setattr(delivery, "_now_millis", lambda: clock[0])
            if screen is not None:
                patch.setattr(delivery, "_settled_screen_hash",
                              lambda *_args: screen(queue))
            if baseline is not None:
                original_baseline = delivery._capture_transcript_baseline

                def landing_baseline(client: HerdrClient,
                                     info: AgentPaneInfo,
                                     typed: str) -> dict[str, object]:
                    if "teaching" in typed:
                        baseline(queue)
                    return original_baseline(client, info, typed)

                patch.setattr(delivery, "_capture_transcript_baseline",
                              landing_baseline)
            if deliver is not None:
                original_deliver = delivery._deliver_one

                def landing_deliver(client: HerdrClient,
                                    info: AgentPaneInfo, text: str, *,
                                    working_timeout: float) -> tuple[bool, str | None]:
                    if "teaching" in text:
                        deliver(queue)
                    return original_deliver(client, info, text,
                                            working_timeout=working_timeout)

                patch.setattr(delivery, "_deliver_one", landing_deliver)
            if claim:
                (queue / "inflight").mkdir(mode=0o700, exist_ok=True)
                descriptor = delivery._take_claim_lock(
                    str(queue / "inflight"), "teach-1.json")
            try:
                result = manager.drain("worker", ready_timeout=30.0)
            finally:
                if descriptor is not None:
                    os.close(descriptor)
        return fake, queue, result

    def turning(label: str, act: Callable[[Path], None],
                ) -> tuple[FakeManagedClient, Path, delivery.QueueResult]:
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        _queue_doc(queue, "inbox", "aaa-1", "first work", queued_at=time.time() - 3600)
        _queue_doc(queue, "inbox", "teach-1", "the teaching", queued_at=time.time() - 120)
        _queue_doc(queue, "inbox", "later-1", "later work", queued_at=time.time() - 30)
        done: list[bool] = []

        def before_effect(_pane: str) -> None:
            if not done:
                done.append(True)
                act(queue)

        fake.before_effect = before_effect
        return fake, queue, manager.drain("worker")

    def tombstoned(queue: Path, **fields: object) -> None:
        if fields:
            _edit(queue / "inbox/teach-1.json", **fields)
        _tombstone(queue, "teach-1", reason="go without it")

    def aside(queue: Path) -> dict[str, object]:
        return cast(dict[str, object],
                    json.loads((queue / "cancelled/teach-1.json").read_text()))

    # At the item's turn and on the reload alike, the tombstone's
    # words survive, a spent and expired copy included. On the
    # reload a retirement also wins over a malformed order, where a
    # deadline alone meets the gate first; the control below the
    # cases is what proves this harness really reloads.
    tomb_cases: tuple[tuple[str, dict[str, object]], ...] = (
        ("plain", {}), ("spent", {"delivery_attempts": 99, "not_after": 1000}))
    for label, fields in tomb_cases:
        def act(queue: Path, fields: dict[str, object] = fields) -> None:
            tombstoned(queue, **fields)

        for site in ("turn", "race"):
            if site == "turn":
                fake, queue, result = turning(f"{site}-tomb-{label}", act)
                typed = ["first work", "later work"]
            else:
                fake, queue, result = racing(f"{site}-tomb-{label}", edit=act)
                typed = ["later work"]
            assert fake.submitted == typed, (label, site, result)
            assert result.cancelled == ("teach-1",) and result.outcome == "delivered"
            assert _copies(queue, "teach-1") == [queue / "cancelled/teach-1.json"]
            assert aside(queue)["cancel_reason"] == "cancelled", aside(queue)
            assert aside(queue)["cancel_detail"] == "go without it", aside(queue)
    fake, queue, result = racing(
        "race-tomb-malformed",
        edit=lambda q: tombstoned(q, delivery_order={"kind": "barrier"}))
    assert fake.submitted == ["later work"] and result.cancelled == ("teach-1",), result
    assert aside(queue)["cancel_detail"] == "go without it", aside(queue)
    fake, queue, result = racing(
        "race-malformed-expired",
        edit=lambda q: _edit(q / "inbox/teach-1.json", not_after=1000,
                             delivery_order={"kind": "barrier"}))
    assert fake.submitted == [] and result.quarantined == ("teach-1",), result
    assert _copies(queue, "teach-1") == [queue / "failed/teach-1.json"]

    # The count keeps its precedence over the reason at both sites:
    # a count that isn't a count quarantines the raw bytes, and the
    # tombstone stands beside the filing it couldn't settle.
    for site in ("turn", "race"):
        if site == "turn":
            fake, queue, result = turning(
                "turn-tomb-invalid",
                lambda q: tombstoned(q, delivery_attempts="many"))
        else:
            fake, queue, result = racing(
                "race-tomb-invalid",
                edit=lambda q: tombstoned(q, delivery_attempts="many"))
        assert result.quarantined == ("teach-1",) and result.cancelled == (), result
        assert _copies(queue, "teach-1") == [queue / "cancel/teach-1.json",
                                             queue / "failed/teach-1.json"], site
        sidecar = json.loads((queue / "failed/teach-1.json.error").read_text())
        assert sidecar["outcome"] == "invalid_message", sidecar
        assert "invalid nonnegative integer delivery_attempts" in sidecar["error"]
        assert json.loads((queue / "failed/teach-1.json").read_text())[
            "delivery_attempts"] == "many"

    # A cancelled copy outranks a tombstone, and an occupied claim
    # lock keeps the tombstone's words too.
    fake, queue, result = turning(
        "turn-cancelled-copy",
        lambda q: _queue_doc(q, "cancelled", "teach-1", "the teaching",
                             cancel_reason="cancelled", cancel_detail="operator word"))
    assert result.cancelled == ("teach-1",), result
    assert aside(queue)["cancel_detail"] == "operator word", aside(queue)
    fake, queue, result = racing(
        "claim-tomb", claim=True,
        baseline=lambda q: _tombstone(q, "teach-1", reason="go without it"))
    assert fake.submitted == ["later work"] and result.cancelled == ("teach-1",), result
    assert aside(queue)["cancel_detail"] == "go without it", aside(queue)

    # A damaged deadline standing in a managed queue gets a torn
    # file's answer, raw bytes intact, and later work goes on. The
    # deep shapes split by interpreter — one reader hits its own
    # recursion limit, a newer one hands the value to the shape
    # bound — so only the surrogate's words are pinned here.
    for label, damaged in (("surrogate", r'"bad \ud800"'),
                           ("deep", "[" * 500 + "]" * 500),
                           ("deepest", "[" * 10000 + "]" * 10000)):
        manager, fake, queue = _worker(tmp_path, monkeypatch, f"damaged-{label}")
        _queue_doc(queue, "inbox", "later-1", "later work", queued_at=time.time() - 30)
        raw = (json.dumps({"id": "teach-1", "text": "the teaching",
                           "queued_at": time.time() - 120})[:-1]
               + ',"not_after":' + damaged + "}")
        planted = queue / "inbox/teach-1.json"
        planted.write_text(raw, encoding="utf-8")
        os.chmod(planted, 0o600)
        result = manager.drain("worker")
        assert fake.submitted == ["later work"], (label, result)
        assert result.quarantined == ("teach-1",) and result.cancelled == (), result
        assert _copies(queue, "teach-1") == [queue / "failed/teach-1.json"], label
        assert (queue / "failed/teach-1.json").read_text(encoding="utf-8") == raw
        sidecar = json.loads((queue / "failed/teach-1.json.error").read_text())
        assert sidecar["outcome"] == "invalid_message", (label, sidecar)
        if label == "surrogate":
            assert "lone surrogate" in sidecar["error"], sidecar
    # The bound itself stays writable on a reason built in memory.
    assert delivery._bounded_cancel_reason(
        str(json.loads(r'"bad \ud800 end"'))) == "bad ? end"

    # A tombstone whose reason doesn't read says nothing rather
    # than crashing the last look and stranding the item in flight
    # under its claim file.
    def surrogate_tombstone(queue: Path) -> None:
        lane = queue / "cancel"
        lane.mkdir(mode=0o700, exist_ok=True)
        planted = lane / "teach-1.json"
        planted.write_text(r'{"id":"teach-1","reason":"bad \ud800 end"}',
                           encoding="utf-8")
        os.chmod(planted, 0o600)

    fake, queue, result = racing("surrogate-tomb", baseline=surrogate_tombstone)
    assert fake.submitted == ["later work"] and result.cancelled == ("teach-1",), result
    assert aside(queue)["cancel_detail"] == "", aside(queue)
    assert not (queue / "inflight/teach-1.json.claim").exists()

    # A deadline that passes during typing ends expired, because
    # the not-staged return asks the reading before it counts a
    # blocked pass. The control is the same prompt without the
    # deadline, and it files at the bound, which is what makes the
    # order observable.
    for label, expired in (("expired", True), ("control", False)):
        clock = [2000]

        def counted(queue: Path, expired: bool = expired) -> None:
            fields: dict[str, object] = {
                "blocked_reason": "foreign_draft", "blocked_passes": 2,
                "blocked_screen": "screen"}
            if expired:
                fields["not_after"] = 3000
            _edit(queue / "inbox/teach-1.json", **fields)

        def unstaged(_queue: Path, clock: list[int] = clock) -> None:
            clock[0] = 4000
            raise delivery._NotStaged(
                "composer already holds unsubmitted text; refusing to append")

        fake, queue, result = racing(f"notstaged-{label}", edit=counted,
                                     deliver=unstaged, clock=clock,
                                     screen=lambda _q: "screen")
        assert fake.submitted == ["later work"], (label, result)
        if expired:
            assert result.cancelled == ("teach-1",) and result.quarantined == ()
            assert result.outcome == "delivered" and result.blocked is None, result
            assert aside(queue)["cancel_reason"] == "expired", aside(queue)
            assert aside(queue)["cancel_detail"] == "not_after 3000 passed at 4000"
            assert aside(queue)["blocked_passes"] == 2, aside(queue)
        else:
            assert result.quarantined == ("teach-1",) and result.cancelled == ()
            filed = json.loads((queue / "failed/teach-1.json").read_text())
            assert filed["blocked_passes"] == 3, filed
            assert str(filed["delivery_error"]).startswith("blocked_foreign_draft:")

    # The second ask covers a tombstone that lands while the settled
    # screen is being read, so the prompt isn't returned to inbox.
    def late_tombstone(queue: Path) -> str:
        _tombstone(queue, "teach-1", reason="late word")
        return "screen"

    def unreadable(_queue: Path) -> None:
        raise delivery._NotStaged("composer_unreadable: nothing reached")

    fake, queue, result = racing("notstaged-late-tomb", deliver=unreadable,
                                 screen=late_tombstone)
    assert fake.submitted == ["later work"] and result.cancelled == ("teach-1",), result
    assert result.blocked is None and aside(queue)["cancel_detail"] == "late word"


def test_a_drain_names_a_duplicate_hold_it_never_reached(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Rust rescans the selected paths when a limit, a deadline or a
    # refusing pane stops it early. This edition named only a hold the
    # loop visited, so an ordinary blocked pane hid the filing behind
    # the first prompt from the watcher reading the blocked reason.
    def hold(queue: Path, identifier: str, queued_at: float) -> None:
        _queue_doc(queue, "inbox", identifier, f"work {identifier}", queued_at=queued_at)
        _queue_doc(queue, "failed", identifier, f"work {identifier}", queued_at=queued_at,
                   possibly_submitted=True, paste_written_at=2.0,
                   delivery_error="it may have been submitted",
                   reached_target="unproven", reached_pane="yes")

    for label in ("refusing", "deadline", "attempt-limit"):
        manager, fake, queue = _worker(tmp_path, monkeypatch, f"unreached-{label}")
        now = time.time()
        _queue_doc(queue, "inbox", "aaa-1", "first work", queued_at=now - 3600,
                   **({"delivery_attempts": 2} if label == "attempt-limit" else {}))
        hold(queue, "teach-1", now - 60)
        if label == "refusing":
            _pane(fake, monkeypatch, "blocked", _DIALOG)
            result = manager.drain("worker", ready_timeout=0)
            assert str(result.blocked).startswith("pane w1:p1 is blocked"), result
        elif label == "deadline":
            # The pane would get the full readiness wait, but the
            # drain's own deadline has already passed.
            _pane(fake, monkeypatch, "working", "unrecognized terminal layout\n")
            result = manager.drain("worker", ready_timeout=30.0, deadline=0.0)
            assert str(result.blocked).startswith(
                "pane w1:p1 did not become idle/done within 0s"), result
        else:
            result = manager.drain("worker", max_attempts=2)
            assert str(result.blocked).startswith(
                "message aaa-1 reached the maximum delivery-attempt count (2 >= 2); "
                "retained pending"), result
        assert fake.submitted == [], (label, result)
        assert result.pending == ("aaa-1", "teach-1") and result.outcome == "pending", result
        # The reason that stopped the drain keeps its place, and the
        # hold stands behind it in the shared words.
        assert str(result.blocked).endswith(
            f"; held by duplicate queue copies: teach-1 also stands filed failed "
            f"({queue / 'failed/teach-1.json'}), so this drain won't type its "
            "pending copy; resend under the same id to recheck arrival, or "
            "cancel it with the Rust edition's cancel verb"), (label, result)

    # The rescan only reads. A torn set, a processed record and a
    # retirement ahead of the hold neither hide it nor move a byte,
    # and the first hold in delivery order is the one named.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "unreached-readonly")
    now = time.time()
    _queue_doc(queue, "inbox", "aaa-1", "first work", queued_at=now - 3600)
    _queue_doc(queue, "inbox", "torn-1", "torn work", queued_at=now - 3000)
    (queue / _ACKED).mkdir(mode=0o700, parents=True, exist_ok=True)
    (queue / _ACKED / "torn-1.json").write_text("{torn", encoding="utf-8")
    _queue_doc(queue, "inbox", "done-1", "typed already", queued_at=now - 2400)
    _queue_doc(queue, "processed", "done-1", "typed already",
               queued_at=now - 2400, confirmed_at=now - 2300)
    hold(queue, "gone-1", now - 1800)
    _queue_doc(queue, "cancelled", "gone-1", "work gone-1", queued_at=now - 1800,
               cancel_reason="cancelled", cancel_detail="not wanted",
               cancelled_at=now - 1700)
    hold(queue, "zzz-1", now - 1200)
    hold(queue, "bbb-1", now - 600)
    before = {path: path.read_bytes() for path in queue.glob("*/*.json")}
    _pane(fake, monkeypatch, "blocked", _DIALOG)
    result = manager.drain("worker", ready_timeout=0, pending_expiry=None)
    assert fake.submitted == [], result
    blocked = str(result.blocked)
    assert "held by duplicate queue copies: zzz-1 also stands filed failed" in blocked, result
    assert "bbb-1 also stands" not in blocked, result
    # Only the prompt the pane refused was written back; everything
    # the rescan looked at keeps its bytes and its lane.
    after = {path: path.read_bytes() for path in queue.glob("*/*.json")}
    assert set(after) == set(before)
    assert all(after[path] == data for path, data in before.items()
               if path.name != "aaa-1.json")

    # A barrier the pane refused leaves both clauses unreached, and
    # they keep the order Rust gives them: the filing, then the gate.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "unreached-gate")
    _queue_doc(queue, "inbox", "aaa-1", "the teaching",
               queued_at=time.time() - 3600, delivery_order=_BARRIER)
    hold(queue, "teach-1", time.time() - 60)
    _pane(fake, monkeypatch, "blocked", _DIALOG)
    result = manager.drain("worker", ready_timeout=0)
    blocked = str(result.blocked)
    assert blocked.index("held by duplicate queue copies: teach-1") < blocked.index(
        "held by delivery order: teach-1 waits for barrier prompt aaa-1"), result

    # Work this drain wasn't asked to take stays out of its answer,
    # as the gate rescan already has it: a start that stops after its
    # brief doesn't report the teaching behind the brief.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "unreached-stop-after")
    _queue_doc(queue, "inbox", "aaa-1", "first work", queued_at=time.time() - 3600)
    hold(queue, "teach-1", time.time() - 60)
    result = manager.drain("worker", stop_after="aaa-1")
    assert fake.submitted == ["first work"], result
    assert result.pending == ("teach-1",) and result.blocked is None, result


def test_a_resend_reads_every_copy_in_the_shared_precedence(tmp_path: Path) -> None:
    # Every phase pair, because taking the first phase let a pending
    # copy outrank a filing and a cancelled copy outrank nothing at
    # all. In flight, then processed, then a decisive filing, then
    # cancelled, then pending, in both editions.
    lanes = {"pending": "inbox", "inflight": "inflight", "delivered": "processed",
             "failed": "failed", "cancelled": "cancelled"}
    order = ["inflight", "delivered", "failed", "cancelled", "pending"]
    at = 0
    for first in order:
        for second in order:
            if order.index(second) <= order.index(first):
                continue
            at += 1
            queue = tmp_path / f"pair-{at}"
            for state in (first, second):
                _queue_doc(queue, lanes[state], "teach-1", "the teaching",
                           possibly_submitted=True, cancel_reason="cancelled",
                           cancel_detail="not wanted", confirmed_at=10.0)
            found = delivery.existing_id(str(queue), "teach-1")
            assert found is not None and found[0] == first, (first, second, found)
            assert Path(found[2]).parent.name == lanes[first], (first, second, found)

    # Both inboxes merge as one pending prompt, and a filing beside
    # the second lane is still the filing.
    for label, extra, state in (("two-inbox", None, "pending"),
                                ("v2-failed", "failed", "failed")):
        queue = tmp_path / label
        _queue_doc(queue, "inbox", "teach-1", "the teaching", queued_at=20.0)
        _queue_doc(queue, "inbox.v2", "teach-1", "the teaching", queued_at=10.0,
                   supersede_key="notice")
        if extra:
            (queue / "inbox" / "teach-1.json").unlink()
            _queue_doc(queue, extra, "teach-1", "the teaching",
                       possibly_submitted=True, reached_target="unproven")
        found = delivery.existing_id(str(queue), "teach-1")
        assert found is not None and found[0] == state, (label, found)
        if state == "pending":
            assert Path(found[2]).parent.name == "inbox"
            assert found[1] is not None and found[1]["queued_at"] == 10.0
            assert found[1]["supersede_key"] == "notice"

    # Archives keep the established acknowledgement flow alone, and
    # the decisive rule decides them beside anything else.
    safe: dict[str, object] = {"delivery_error": "blocked: nothing was typed",
                               "reached_target": "proven_not", "reached_pane": "no"}
    unsafe: dict[str, object] = {"possibly_submitted": True,
                                 "reached_target": "unproven", "reached_pane": "yes"}
    cases: list[tuple[str, dict[str, object], str | None, str | None]] = [
        ("safe-alone", safe, None, None), ("unsafe-alone", unsafe, None, None),
        ("barrier-alone", {**safe, "delivery_order": _BARRIER}, None, "failed"),
        ("safe-pending", safe, "inbox", "pending"),
        ("unsafe-pending", unsafe, "inbox", "failed"),
        ("typed-pending", {"typing_began": True}, "inbox", "failed"),
        ("bound-pending", {"delivery_error": "out_of_attempts: bound",
                           "reached_target": "proven_not"}, "inbox", "failed"),
        ("safe-cancelled", safe, "cancelled", "cancelled"),
        ("archive-failed", safe, "failed", "failed"),
        ("archive-processed", unsafe, "processed", "delivered"),
    ]
    for label, fields, beside, wanted in cases:
        queue = tmp_path / label
        _queue_doc(queue, _ACKED, "teach-1", "the teaching", **fields)
        if beside:
            _queue_doc(queue, beside, "teach-1", "the teaching",
                       **({"delivery_order": _BARRIER}
                          if "delivery_order" in fields else {}))
        found = delivery.existing_id(str(queue), "teach-1")
        assert (None if found is None else found[0]) == wanted, (label, found)
        # A receipt answers the same set, archives alone included.
        receipt, _code = delivery.receipt_document(str(queue), "teach-1")
        expected = "failed" if wanted is None else wanted
        assert receipt["state"] in (expected, "held"), (label, receipt)
        if expected == "failed":
            assert receipt["acknowledged"] is (beside != "failed"), (label, receipt)

    # A lone torn archive stays forensic, a torn duplicate and a
    # disagreement refuse, and internal work counts any archive.
    queue = tmp_path / "torn-archive"
    (queue / _ACKED).mkdir(mode=0o700, parents=True)
    (queue / _ACKED / "teach-1.json").write_text("{torn", encoding="utf-8")
    item = delivery.InternalQueueItem("teach-1", "the teaching", send_kind="orientation")
    assert delivery.existing_id(str(queue), "teach-1") is None
    assert delivery._internal_item_standing(str(queue), item, None) is False
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    with pytest.raises(AgentDeliveryError):
        delivery.existing_id(str(queue), "teach-1")
    with pytest.raises(AgentDeliveryError):
        delivery._internal_item_standing(str(queue), item, None)

    for label, lanes_standing, stands in (
            ("internal-processed", ("processed", "failed"), True),
            ("internal-archive", (_ACKED, "inbox"), False)):
        queue = tmp_path / label
        for lane in lanes_standing:
            _queue_doc(queue, lane, "teach-1", "the teaching", **safe)
        if stands:
            assert delivery._internal_item_standing(str(queue), item, None) is True
        else:
            with pytest.raises(AgentDeliveryError, match="filed failed"):
                delivery._internal_item_standing(str(queue), item, None)


def test_resends_settle_heal_and_refuse_duplicate_sets(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A processed record beside a filing answers delivered and takes
    # the filing with it, draining or queueing alone.
    for label, barrier in (("send-processed", True), ("queue-processed", False)):
        manager, fake, queue = _worker(tmp_path, monkeypatch, label)
        extra: dict[str, object] = {"delivery_order": _BARRIER} if barrier else {}
        _queue_doc(queue, "failed", "teach-1", "the teaching",
                   possibly_submitted=True, reached_target="unproven", **extra)
        _queue_doc(queue, "processed", "teach-1", "the teaching",
                   confirmed_at=time.time(), **extra)
        result = (manager.send("worker", "the teaching", message_id="teach-1")
                  if barrier else
                  manager.queue_only("worker", "the teaching", message_id="teach-1"))
        assert result.outcome == "delivered" and fake.submitted == [], result
        assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]

    # Transcript proof for a filing with a pending duplicate settles
    # the whole set without typing the duplicate.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "proof-pending")
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    _queue_doc(queue, "failed", "teach-1", "the teaching", possibly_submitted=True,
               typing_began=True, delivery_error="it may have been submitted",
               reached_target="unproven", reached_pane="yes")
    pane = manager.get("worker").pane_id
    assert pane is not None
    fake.transcripts.setdefault(pane, []).append("the teaching")
    monkeypatch.setattr(fake, "read_screen", fake.read_scrollback)
    result = manager.send("worker", "the teaching", message_id="teach-1")
    assert result.outcome == "delivered" and fake.submitted == [], result
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]

    # The managed queue-only recheck routes by the new precedence,
    # so proven non-arrival heals the pending copy the drain held
    # and the next drain types it exactly once.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "heal")
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    _queue_doc(queue, "failed", "teach-1", "the teaching", possibly_submitted=True,
               typing_began=True, delivery_attempts=1,
               delivery_error="the paste may have been submitted",
               reached_target="unproven", reached_pane="yes")
    monkeypatch.setattr(fake, "read_screen", fake.read_scrollback)
    result = manager.queue_only("worker", "the teaching", message_id="teach-1")
    assert result.outcome == "pending", result
    assert _copies(queue, "teach-1") == [queue / "inbox" / "teach-1.json"]
    assert manager.drain("worker").delivered == ("teach-1",)
    assert fake.submitted == ["the teaching"]

    # A cancelled copy outranks pending work in both send shapes.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "pend-cancelled")
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    _queue_doc(queue, "cancelled", "teach-1", "the teaching",
               cancel_reason="cancelled", cancel_detail="not wanted",
               cancelled_at=time.time())
    for send in (manager.send, manager.queue_only):
        with pytest.raises(AgentDeliveryError, match="set aside untyped"):
            send("worker", "the teaching", message_id="teach-1")
    assert fake.submitted == []

    # A cancel the drain itself made, or one that landed while it
    # ran, answers set aside in the Rust words rather than vanished.
    _queue_doc(queue, "cancelled", "gone-1", "work", cancel_reason="expired",
               cancel_detail="not_after passed")
    empty = delivery.QueueResult("gone-1", (), (), ())
    with pytest.raises(AgentDeliveryError, match=r"set aside untyped \(expired: not_after"):
        delivery._send_outcome(str(queue), "gone-1", empty, max_artifact_bytes=None)
    _queue_doc(queue, "cancelled", "bare-1", "work")
    with pytest.raises(AgentDeliveryError, match=r"\(cancelled: \); it is retained"):
        delivery._send_outcome(str(queue), "bare-1", empty, max_artifact_bytes=None)


def test_recovery_judges_copies_before_it_touches_the_claim(tmp_path: Path) -> None:
    # A disagreement used to strip the claim's tracking stamps before
    # it refused, so removing the wrong filing left a quarantine
    # where the claim could have settled. The bytes stay identical.
    queue = tmp_path / "disagree"
    _queue_doc(queue, "inflight", "teach-1", "a different prompt",
               delivery_order=_BARRIER, paste_tracking=True,
               inflight_from="inbox", paste_started_at=2.0)
    _queue_doc(queue, "failed", "teach-1", "the teaching", delivery_order=_BARRIER)
    claim = queue / "inflight" / "teach-1.json"
    before = claim.read_bytes()
    with pytest.raises(AgentDeliveryError, match="disagree on text"):
        delivery._recover_inflight(str(queue / "inflight"), str(queue / "failed"))
    assert claim.read_bytes() == before

    # A torn claim beside another copy refuses the same way, while a
    # lone torn claim keeps its raw quarantine.
    for label, beside in (("torn-duplicate", True), ("torn-lone", False)):
        queue = tmp_path / label
        (queue / "inflight").mkdir(mode=0o700, parents=True)
        (queue / "failed").mkdir(mode=0o700, parents=True)
        claim = queue / "inflight" / "teach-1.json"
        claim.write_text("{torn", encoding="utf-8")
        if beside:
            _queue_doc(queue, "inbox", "teach-1", "the teaching")
            with pytest.raises(
                    AgentDeliveryError,
                    match="unreadable in-flight copy .* beside other queue copies"):
                delivery._recover_inflight(str(queue / "inflight"), str(queue / "failed"))
            assert claim.read_bytes() == b"{torn"
        else:
            assert delivery._recover_inflight(
                str(queue / "inflight"), str(queue / "failed")) == ["teach-1"]
            assert (queue / "failed" / "teach-1.json").read_bytes() == b"{torn"

    # A processed record settles the claim and the filing with it,
    # and the claim is neither quarantined nor recovered.
    queue = tmp_path / "processed"
    for lane in ("inflight", "failed", "processed"):
        _queue_doc(queue, lane, "teach-1", "the teaching", delivery_order=_BARRIER,
                   possibly_submitted=True, paste_tracking=True)
    assert delivery._recover_inflight(str(queue / "inflight"), str(queue / "failed")) == []
    assert _copies(queue, "teach-1") == [queue / "processed" / "teach-1.json"]


def test_copies_check_their_id_and_keep_the_latest_release(tmp_path: Path) -> None:
    queue = tmp_path / "queue"
    _queue_doc(queue, "inbox", "teach-1", "the teaching")
    _edit(queue / "inbox" / "teach-1.json", id="other-1")
    with pytest.raises(AgentDeliveryError) as raised:
        delivery._queue_copies_for(str(queue), "teach-1")
    assert str(raised.value) == (
        f'queue artifact {queue / "inbox" / "teach-1.json"} contains a different '
        'message id "other-1" than its file name "teach-1"; nothing was moved, '
        "so inspect the copy and remove or rename the one that isn't this prompt")
    # A missing id stays allowed: the file name is the identifier.
    document = json.loads((queue / "inbox" / "teach-1.json").read_text())
    document.pop("id")
    (queue / "inbox" / "teach-1.json").write_text(json.dumps(document), encoding="utf-8")
    assert len(delivery._queue_copies_for(str(queue), "teach-1")) == 1

    def copy(name: str, **fields: object) -> delivery._StandingItem:
        return delivery._StandingItem(
            "teach-1", f"/{name}/teach-1.json",
            {"id": "teach-1", "text": "the teaching", **fields}, "failed")

    merged = delivery._merge_queue_copies("teach-1", [
        copy("failed", delivery_order_released_at=9000.0,
             delivery_order_release_reason="late", typed_as="batch one"),
        copy(_ACKED, delivery_order_released_at=1000.0,
             delivery_order_release_reason="early", typed_as="batch two"),
        copy("failed-archive-2", delivery_order_released_at=9000.0,
             delivery_order_release_reason="tie")])
    # The latest finite release wins with its reason, a tie keeps the
    # first, and batch composition may change typed_as freely.
    assert merged["delivery_order_released_at"] == 9000.0
    assert merged["delivery_order_release_reason"] == "late"
    with pytest.raises(AgentDeliveryError, match="disagree on id"):
        delivery._merge_queue_copies("teach-1", [
            copy("failed"), delivery._StandingItem(
                "teach-1", "/inbox/teach-1.json",
                {"id": "other-1", "text": "the teaching"}, "pending")])


def test_copies_agree_on_their_send_kind_or_refuse(tmp_path: Path) -> None:
    def copies(*fields: dict[str, object]) -> list[delivery._StandingItem]:
        return [delivery._StandingItem(
                    "teach-1", f"/lane-{at}/teach-1.json",
                    {"id": "teach-1", "text": "the teaching", **stamps}, "failed")
                for at, stamps in enumerate(fields)]

    # An absent or null kind is a copy that predates the stamp, so it
    # loses in either copies order, the base copy included. A kind
    # only one copy carries stands as written, unknown ones too, and
    # two unstamped copies stay unstamped.
    brief: dict[str, object] = {"send_kind": "brief"}
    null: dict[str, object] = {"send_kind": None}
    for fields, wanted in (
            (({}, brief), "brief"), ((brief, {}), "brief"),
            ((null, brief), "brief"), ((brief, null), "brief"),
            ((null, {}, {"send_kind": "orientation"}), "orientation"),
            (({"send_kind": "ordinary"}, {}), "ordinary"),
            (({"send_kind": "from-the-future"}, null), "from-the-future"),
            (({"send_kind": "from-the-future"},
              {"send_kind": "from-the-future"}), "from-the-future")):
        merged = delivery._merge_queue_copies("teach-1", copies(*fields))
        assert merged["send_kind"] == wanted, fields
    assert "send_kind" not in delivery._merge_queue_copies("teach-1", copies({}, {}))

    # Two producers stamping one identifier differently aren't
    # provably one prompt, so the merge refuses in the words every
    # identity field uses. There's no legacy exception for ordinary,
    # and kinds this build doesn't know compare exactly as written
    # rather than collapsing into one unknown.
    with pytest.raises(AgentDeliveryError) as raised:
        delivery._merge_queue_copies(
            "teach-1", copies(brief, {"send_kind": "orientation"}))
    assert str(raised.value) == (
        "message teach-1 has duplicate queue copies that disagree on send_kind "
        "(/lane-0/teach-1.json, /lane-1/teach-1.json); nothing was moved, so "
        "inspect the copies and remove the one that isn't this prompt")
    for first, second in (("ordinary", "brief"), ("from-the-future", "brief"),
                          ("from-the-future", "also-from-the-future"), (7, "7")):
        with pytest.raises(AgentDeliveryError, match="disagree on send_kind"):
            delivery._merge_queue_copies("teach-1", copies(
                {"send_kind": first}, {}, {"send_kind": second}))

    # The same refusal reaches a real queue whole: a resend judges
    # the filing beside the pending copy and moves neither.
    queue = tmp_path / "queue"
    _queue_doc(queue, "inbox", "teach-1", "the teaching", send_kind="brief")
    _queue_doc(queue, "failed", "teach-1", "the teaching", send_kind="orientation",
               possibly_submitted=True, reached_target="unproven")
    before = {path: path.read_bytes() for path in _copies(queue, "teach-1")}
    with pytest.raises(AgentDeliveryError, match="disagree on send_kind"):
        delivery.existing_id(str(queue), "teach-1")
    assert {path: path.read_bytes() for path in _copies(queue, "teach-1")} == before


def test_a_failed_barrier_duplicate_still_holds_the_backlog(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The gate ranks the pending barrier as its holding filing, so
    # the duplicate hold doesn't let the backlog type untaught, and
    # the attempt bound never gets to file the pending copy either.
    manager, fake, queue = _worker(tmp_path, monkeypatch, "barrier-duplicate")
    _older(queue)
    _queue_doc(queue, "inbox", "teach-1", "the teaching", delivery_order=_BARRIER,
               delivery_attempts=3, tui_delivery_attempts=3)
    _queue_doc(queue, "failed", "teach-1", "the teaching", delivery_order=_BARRIER,
               possibly_submitted=True, paste_written_at=2.0,
               reached_target="unproven")
    result = manager.drain("worker")
    assert fake.submitted == [] and result.delivered == (), result
    assert set(result.pending) == {"old-1", "teach-1"}, result
    assert result.blocked is not None
    # Rust's clause order: the duplicate hold leads, and the gate
    # follows it, so the cross differential compares byte for byte.
    assert result.blocked.startswith(
        "held by duplicate queue copies: teach-1"), result
    assert "; held by delivery order" in result.blocked, result

    # A safe archive faces expiry as the clear pending copy it is.
    plain = tmp_path / "safe-aged"
    _queue_doc(plain, "inbox", "w-1", "work", queued_at=0.0)
    _queue_doc(plain, _ACKED, "w-1", "work", queued_at=0.0,
               delivery_error="blocked: nothing was typed",
               reached_target="proven_not", reached_pane="no")
    assert delivery.expire_pending(str(plain), 60.0, 100000.0) == ["w-1"]
    assert (plain / "cancelled" / "w-1.json").exists()


def test_a_lone_misnamed_filing_counts_as_reclassification_work(
        tmp_path: Path) -> None:
    # The drain resolves the pane only where reclassification could
    # act (#3412), and a filing naming a different id than its file
    # is such work whatever else stands: the scan refuses that copy
    # by name, so the pre-check mustn't let a drain ignore it, or
    # let a misnamed barrier hold the queue in its place.
    plain = tmp_path / "plain-mismatch"
    _queue_doc(plain, "failed", "a-1", "another prompt", id="other-1")
    assert delivery._has_reclassification_work(str(plain), None)

    archived = tmp_path / "archived-barrier-mismatch"
    _queue_doc(archived, _ACKED, "teach-1", "the teaching", id="other-1",
               delivery_order=_BARRIER)
    assert delivery._has_reclassification_work(str(archived), None)

    # The control keeps its answer: a lone filing that wasn't
    # possibly submitted, under its own name or none, is the one
    # candidate reclassification always passes over.
    control = tmp_path / "lone-plain"
    _queue_doc(control, "failed", "a-1", "the prompt")
    assert not delivery._has_reclassification_work(str(control), None)
    # None is the other half of that control, since a missing id
    # stays allowed where a present one has to agree.
    unnamed = tmp_path / "lone-no-id"
    (unnamed / "failed").mkdir(parents=True)
    delivery._atomic_json(str(unnamed / "failed" / "a-1.json"),
                          {"text": "the prompt", "queued_at": time.time() - 60})
    assert not delivery._has_reclassification_work(str(unnamed), None)
