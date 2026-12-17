"""``!nobots`` anywhere in a chat message keeps it from the bridge (#3171).

Python chat is a real single-coordinator bridge, and it has no bang commands,
bound threads or ``!help``. The token still has to work on the paths this
edition does have: the live stream, a possible reply echo the stream would
otherwise defer, and the polling reconciliation a ``tick`` runs.
"""

from __future__ import annotations

import threading
from pathlib import Path

import pytest

from agentctl.chat import _read
from agentctl.chat_runtime import _Runtime
from tests.test_herdr_chat import setup


def _message(
    identifier: str,
    text: str,
    *,
    sender: str = "users/owner",
    second: int = 0,
    thread: str = "one",
    thread_reply: bool = False,
) -> dict[str, object]:
    return {
        "id": f"spaces/test/messages/{identifier}",
        "text": text,
        "sender": sender,
        "thread": f"spaces/test/threads/{thread}",
        "created_at": f"2026-01-02T00:00:{second:02d}Z",
        "thread_reply": thread_reply,
    }


@pytest.mark.parametrize("text", [
    "!nobots",
    "!nobots humans only",
    "humans only !nobots please",
    "humans only !nobots",
    "humans only !nobots.",
    "humans only (!nobots)",
    "humans\n!nobots\nonly",
    "even `!nobots` in code",
    'even "!nobots" quoted',
    "!nobotsx first, then !nobots",
])
def test_the_token_counts_anywhere_it_stands_alone(text: str) -> None:
    from agentctl.chat import _contains_no_bots_token

    assert _contains_no_bots_token(text)


@pytest.mark.parametrize("text", [
    "ordinary work",
    "this !nobotsx delivers",
    "x!nobots delivers",
    "!nobots_1 delivers",
    "_!nobots delivers",
    "!nobots2 delivers",
    "café!nobots delivers",
    "!nobotsé delivers",
    "!Nobots delivers",
    "!NOBOTS delivers",
])
def test_a_longer_word_or_another_spelling_is_not_the_token(text: str) -> None:
    from agentctl.chat import _contains_no_bots_token

    assert not _contains_no_bots_token(text)


def test_a_poll_drops_tagged_messages_silently_and_delivers_the_rest(tmp_path: Path) -> None:
    bridge, harness, chat = setup(tmp_path)
    chat.messages = [
        _message("middle", "humans only !nobots please", second=1),
        _message("start", "!nobots humans only", second=2),
        _message("thread", "in this thread too !nobots", second=3,
                 thread="bound", thread_reply=True),
        _message("stranger", "not for the bots !nobots", sender="users/guest", second=4),
        # This edition answers no bang command, so without the token this
        # text would become an ordinary request.
        _message("command", "!help !nobots", second=5),
        _message("latest", "the newest is tagged too !nobots.", second=6),
    ]
    bridge.tick()

    assert list((tmp_path / "requests").glob("*.json")) == []
    assert harness.prompts == []
    assert [call for call in chat.calls if call["action"] in ("react", "send")] == []
    # The poll still moves past the tagged messages, as it does for a sender
    # it doesn't allow. A held high-water mark would offer them for ever.
    assert _read(tmp_path / "bridge.json")["high_water"] == "2026-01-02T00:00:06Z"

    chat.messages.extend([
        _message("substring", "this !nobotsx delivers", second=7),
        _message("normal", "run the tests", second=8),
    ])
    bridge.tick()

    assert len(list((tmp_path / "requests").glob("*.json"))) == 2
    assert len(harness.prompts) == 2
    assert any("this !nobotsx delivers" in prompt for prompt in harness.prompts)
    assert any("run the tests" in prompt for prompt in harness.prompts)
    assert len([call for call in chat.calls if call["action"] == "react"]) == 2


def test_the_stream_drops_a_tagged_message_and_a_tagged_echo(tmp_path: Path) -> None:
    bridge, _, _ = setup(tmp_path)
    runtime = _Runtime(bridge, 300, "test-chat", threading.Event())
    try:
        runtime._input_event({"type": "checkpoint", "cursor": "last-valid"})
        kind, key = runtime._input_event({
            "type": "message",
            "message": _message("live", "humans only !nobots", second=1),
            "cursor": "after-live",
        })
        assert (kind, key) == ("message", None)
        assert _read(tmp_path / "input.json")["cursor"] == "after-live"
        assert list((tmp_path / "requests").glob("*.json")) == []
        assert list(runtime.deferred.glob("*.json")) == []

        # A possible reply echo is written to deferred/ before ingest can
        # judge it, so the stream has to drop the token before that write.
        echo = _message("echo", "[test-agent] humans only !nobots", second=2)
        runtime.pending_texts[str(echo["text"])] = 1
        assert runtime._possible_echo(echo)
        kind, key = runtime._input_event(
            {"type": "message", "message": echo, "cursor": "after-echo"})
        assert (kind, key) == ("message", None)
        assert _read(tmp_path / "input.json")["cursor"] == "after-echo"
        assert list((tmp_path / "requests").glob("*.json")) == []
        assert list(runtime.deferred.glob("*.json")) == []
        assert runtime.deferred_messages == {}
    finally:
        runtime.stop.set()
        runtime.local.close()
        for pool in runtime.pools.values():
            pool.shutdown(wait=True, cancel_futures=True)
