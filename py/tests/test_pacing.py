import json
from pathlib import Path

from agentctl.agent import _pacing_due


def test_owner_never_waits_and_spends_only_owner_budget(tmp_path: Path) -> None:
    now = 36_100.0
    processed: list[dict[str, object]] = [
        {"id": "chat-" + "a" * 64, "text": "owner", "confirmed_at": now - 1},
        {"id": "m1", "text": "agent", "confirmed_at": now - 1},
    ]
    document: dict[str, object] = {"id": "chat-" + "b" * 64, "text": "please", "sender_agent": "lane", "queued_at": now - 3}
    assert _pacing_due(str(document["id"]), document, processed, now,
                       budget=1, state_dir=str(tmp_path), recipient="coordinator")
    reminder = json.loads((tmp_path / "pacing-reminders.jsonl").read_text())
    assert reminder == {"sender": "lane", "recipient": "coordinator",
                        "spent": 2, "budget": 1, "at": now}
    telemetry = json.loads((tmp_path / "pacing-telemetry.jsonl").read_text())
    assert telemetry["sender"] == "lane" and telemetry["tier"] == "owner"
    assert telemetry["message_id"] == document["id"] and telemetry["queued_at"] == now - 3


def test_console_owner_and_spacing(tmp_path: Path) -> None:
    now = 1_000.0
    processed: list[dict[str, object]] = [{"id": "m1", "text": "x", "confirmed_at": now - 10, "sender_agent": "lane"}]
    console: dict[str, object] = {"id": "c1", "text": "[from human@host-a via agentctl]\nplease"}
    assert _pacing_due("c1", console, processed, now, budget=0,
                       state_dir=str(tmp_path), recipient="coordinator")
    assert json.loads((tmp_path / "pacing-reminders.jsonl").read_text())["sender"] == "human@host-a"
    update: dict[str, object] = {"id": "m2", "text": "x", "sender_agent": "lane"}
    assert not _pacing_due("m2", update, processed, now)
    assert _pacing_due("m2", update, processed, now + 45)
    # A claimed owner tier proves nothing, and a short chat- id is no bridge request.
    spoof: dict[str, object] = {"id": "chat-short", "text": "x", "pacing_tier": "owner"}
    assert not _pacing_due("chat-short", spoof, processed, now)


def test_no_registered_recipient_spaces_but_writes_no_rows(tmp_path: Path) -> None:
    now = 1_000.0
    processed: list[dict[str, object]] = [{"id": "m1", "text": "x", "confirmed_at": now - 5}]
    for recipient in (None, "../worker"):
        update: dict[str, object] = {"id": "m2", "text": "x", "sender_agent": "lane"}
        assert not _pacing_due("m2", update, processed, now,
                               state_dir=str(tmp_path), recipient=recipient)
        console: dict[str, object] = {"id": "c1", "text": "[from human@host-a via agentctl]\nplease"}
        assert _pacing_due("c1", console, processed, now, budget=0,
                           state_dir=str(tmp_path), recipient=recipient)
    assert not (tmp_path / "pacing-telemetry.jsonl").exists()
    assert not (tmp_path / "pacing-reminders.jsonl").exists()
