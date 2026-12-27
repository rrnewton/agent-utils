"""The Python drain's copy of the chat prompt's send-time opening.

The expected texts are the Rust tests' (rs/agentctl/src/prompt_time.rs): both drains must type the
same opening for the same queue document at the same instant.
"""

from __future__ import annotations

import calendar
import errno
import fcntl
import json
import os
import struct
import time
from collections.abc import Iterator
from pathlib import Path
from typing import cast

import pytest

import agentctl.prompt_time as prompt_time
from agentctl.agent import Target, drain, enqueue
from agentctl.client import AgentPaneInfo, HerdrClient, Pane
from agentctl.errors import AgentDeliveryError

# 2026-10-07T12:45:00Z, 8:45 AM EDT.
MORNING = 1_791_377_100


def at(seconds: int, nanos: int = 0) -> int:
    return seconds * 1_000_000_000 + nanos


@pytest.fixture(autouse=True)
def eastern(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    monkeypatch.setenv("TZ", "EST5EDT,M3.2.0,M11.1.0")
    time.tzset()
    yield
    monkeypatch.undo()
    time.tzset()


def test_rfc3339_reads_utc_fractions_offsets_and_leap_seconds() -> None:
    assert prompt_time.rfc3339_instant("2026-10-07T12:45:00Z") == (MORNING, 0, False)
    assert prompt_time.rfc3339_instant("2026-10-07T08:45:00-04:00") == (MORNING, 0, False)
    assert prompt_time.rfc3339_instant("2026-10-07T18:15:00+05:30") == (MORNING, 0, False)
    assert prompt_time.rfc3339_instant("1969-12-31T23:59:59Z") == (-1, 0, False)
    assert prompt_time.rfc3339_instant("2026-10-07t12:45:00.123456z") == (MORNING, 123_456_000, False)
    assert prompt_time.rfc3339_instant("2026-10-07T12:44:59.9999999999Z") == (MORNING - 1, 999_999_999, True)
    assert prompt_time.rfc3339_instant("2016-12-31T23:59:60Z") == (1_483_228_799, 999_999_999, False)


@pytest.mark.parametrize("value", [
    "", "2026-10-07", "2026-10-07 12:45:00Z", "2026-10-07T12:45:00", "2026-10-07T12:45:00.Z",
    "2026-13-07T12:45:00Z", "2025-02-29T12:45:00Z", "2026-10-07T24:00:00Z",
    "2026-10-07T12:45:00+0400", "2026-10-07T12:45:00+24:00", "2026-10-07T12:45:00Zjunk",
    # Digits other than ASCII ones, in the fields, the fraction and the offset.
    "\uff12\uff10\uff12\uff16-10-07T12:45:00Z", "2026-10-07T12:45:00.\u0660Z",
    "2026-10-07T12:45:00.5\u0661Z", "2026-10-07T12:45:00+0\u0664:00",
])
def test_rfc3339_rejects_what_the_subscription_crate_rejects(value: str) -> None:
    assert prompt_time.rfc3339_instant(value) is None


def test_the_opening_matches_the_rust_drain() -> None:
    assert prompt_time.opening("2026-10-07T12:45:00Z", at(MORNING + 119)) == "Sent 2026.10.07:08:45 EDT. "
    assert prompt_time.opening("2026-10-07T12:50:00Z", at(MORNING)) == "Sent 2026.10.07:08:50 EDT. "
    assert prompt_time.opening("2026-10-07T12:44:59.9999999999Z", at(MORNING)) == "Sent 2026.10.07:08:44 EDT. "
    assert prompt_time.opening("2026-10-07T12:45:00.5Z", at(MORNING + 120)) == "Sent 2026.10.07:08:45 EDT. "
    assert (prompt_time.opening("2026-10-07T12:45:00.5Z", at(MORNING + 120, 500_000_000))
            == "Sent 2026.10.07:08:45 EDT, delivered 2 min later. ")
    for waited, words in [(120, "2 min"), (3_599, "59 min"), (3_600, "1 h 0 min"),
                          (3_600 + 12 * 60 + 30, "1 h 12 min"), (34 * 3_600 + 5 * 60, "1 d 10 h")]:
        assert (prompt_time.opening("2026-10-07T12:45:00Z", at(MORNING + waited))
                == f"Sent 2026.10.07:08:45 EDT, delivered {words} later. ")
    assert prompt_time.opening("yesterday", at(MORNING)) == ""


def leap_second_utc() -> bytes:
    """The compiled `right/UTC` zone, which newer distributions no longer install."""
    days = [f"{year}-06-30" for year in (1972, 1981, 1982, 1983, 1985, 1992, 1993, 1994, 1997, 2012, 2015)]
    days += [f"{year}-12-31" for year in (
        1972, 1973, 1974, 1975, 1976, 1977, 1978, 1979, 1987, 1989, 1990, 1995, 1998, 2005, 2008, 2016)]
    leaps = b"".join(
        struct.pack(">ll", calendar.timegm(time.strptime(day, "%Y-%m-%d")) + 86_400 + before, before + 1)
        for before, day in enumerate(sorted(days)))
    counts = struct.pack(">6l", 0, 0, len(days), 0, 1, 4)
    return b"TZif" + bytes(16) + counts + struct.pack(">lBB", 0, 0, 0) + b"UTC\0" + leaps


def test_the_stamp_uses_calendar_arithmetic_under_a_leap_second_zone(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path,
) -> None:
    zone = tmp_path / "right-utc"
    zone.write_bytes(leap_second_utc())
    monkeypatch.setenv("TZ", f":{zone}")
    time.tzset()
    assert prompt_time.opening("2017-01-01T00:00:00Z", at(1_483_228_800)) == "Sent 2017.01.01:00:00 UTC. "


def test_a_clock_the_rust_drain_reads_in_milliseconds_is_read_the_same_way() -> None:
    # 119.9995 seconds after creation at millisecond resolution, 120.0000 at nanosecond.
    queued = "Sent 2026.10.07:08:45 EDT. Request."
    recorded = "Sent 2026.10.07:08:45 EDT. "
    sent_at = "2026-10-07T12:45:00.0005Z"
    assert prompt_time.retime(queued, sent_at, recorded, at(MORNING + 120, 500_000)) == queued
    assert (prompt_time.retime(queued, sent_at, recorded, at(MORNING + 120, 1_000_000))
            == "Sent 2026.10.07:08:45 EDT, delivered 2 min later. Request.")


def test_retime_keeps_the_stored_text_when_the_opening_cannot_be_rendered(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def broken(_created_at: str, _now_nanos: int) -> str:
        raise ValueError("year 0 is out of range")

    monkeypatch.setattr(prompt_time, "opening", broken)
    queued = "Sent 2026.10.07:08:45 EDT. Request."
    assert prompt_time.retime(queued, "2026-10-07T12:45:00Z", "Sent 2026.10.07:08:45 EDT. ", at(MORNING)) == queued


def test_retime_never_raises_once_the_prompt_is_in_flight(monkeypatch: pytest.MonkeyPatch) -> None:
    def broken(_seconds: float | None = None) -> time.struct_time:
        raise OverflowError("timestamp out of range for platform time_t")

    monkeypatch.setattr(time, "localtime", broken)
    queued = "Sent 2026.10.07:08:45 EDT. Request."
    retimed = prompt_time.retime(queued, "2026-10-07T12:45:00Z", "Sent 2026.10.07:08:45 EDT. ", at(MORNING))
    assert retimed == "Sent 2026.10.07:12:45 UTC. Request."


def test_retime_replaces_only_the_exact_recorded_opening() -> None:
    queued = "Sent 2026.10.07:08:45 EDT. The user's request arrived."
    recorded = "Sent 2026.10.07:08:45 EDT. "
    assert (prompt_time.retime(queued, "2026-10-07T12:45:00Z", recorded, at(MORNING + 72 * 60))
            == "Sent 2026.10.07:08:45 EDT, delivered 1 h 12 min later. The user's request arrived.")
    # A record that does not fit leaves the text as stored, never cut. The stale opening is
    # longer than the real one and ends inside the request's text, where cutting by its length
    # alone would lose the start of the request.
    long_request = "Sent 2026.10.07:08:45 EDT. The user wants the lock released before starting a task."
    stale = "Sent 2026.10.07:08:45 EDT, delivered 1 h 12 min later. "
    assert prompt_time.retime(long_request, "2026-10-07T12:45:00Z", stale, at(MORNING)) == long_request
    for sent_at, opening in [("2026-10-07T12:45:00Z", stale), ("2026-10-07T12:45:00Z", ""),
                             ("2026-10-07T12:45:00Z", "Sent"), ("soon", recorded),
                             (None, recorded), ("2026-10-07T12:45:00Z", None)]:
        assert prompt_time.retime(queued, sent_at, opening, at(MORNING)) == queued


class _Pane:
    """A Codex pane that is idle, and records each prompt typed into it."""

    def __init__(self) -> None:
        self.runs: list[str] = []

    def panes(self, workspace_id: str | None = None) -> tuple[Pane, ...]:
        del workspace_id
        return (Pane("w1:p1", "w1:t1", "w1"),)

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        return AgentPaneInfo(pane_id, "w1", "/work", "codex", "idle", "codex", "session-1")

    def workspace_label(self, workspace_id: str) -> str:
        del workspace_id
        return "acme"

    def prompt_agent(self, pane_id: str, text: str) -> None:
        del pane_id
        self.runs.append(text)

    def wait_agent_status(self, pane_id: str, state: str, timeout_ms: int) -> None:
        del pane_id, timeout_ms
        assert state == "working"

    def read(self, pane_id: str, *, source: str, lines: int) -> str:
        del pane_id, source, lines
        return ""


def test_a_clock_that_fails_leaves_the_prompt_typed_as_stored(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    enqueue(str(tmp_path), "placeholder", message_id="chat-clockless")
    path = tmp_path / "inbox/chat-clockless.json"
    document = json.loads(path.read_text())
    document.update({
        "text": "Sent 2026.10.07:08:45 EDT. The user's request.",
        "sent_at": "2026-10-07T12:45:00Z",
        "opening": "Sent 2026.10.07:08:45 EDT. ",
    })
    path.write_text(json.dumps(document))

    def no_clock() -> int:
        raise OSError("clock_gettime failed")

    monkeypatch.setattr(time, "time_ns", no_clock)
    pane = _Pane()
    target = Target(pane_id="w1:p1", session_agent="codex", session_value="session-1",
                    expected_agent="codex", expected_workspace="acme", expected_cwd="/work")
    result = drain(cast(HerdrClient, pane), target, str(tmp_path))
    assert result.delivered == ("chat-clockless",)
    assert pane.runs == ["Sent 2026.10.07:08:45 EDT. The user's request."]


def test_a_clock_that_fails_refuses_a_deadline_it_cant_judge(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Selection refuses a positive deadline it can't judge, so the
    # queue refuses whole and nothing is typed or cancelled. A
    # far-future sentinel would have expired this prompt into
    # cancelled/ and recorded a deadline nobody knew had passed.
    enqueue(str(tmp_path), "hand edited", message_id="chat-deadline")
    path = tmp_path / "inbox/chat-deadline.json"
    document = json.loads(path.read_text())
    document["not_after"] = 1_000
    path.write_text(json.dumps(document))

    def no_clock() -> int:
        raise OSError("clock_gettime failed")

    monkeypatch.setattr(time, "time_ns", no_clock)
    pane = _Pane()
    with pytest.raises(AgentDeliveryError, match="carries not_after"):
        drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == []
    assert path.exists()
    assert not (tmp_path / "cancelled/chat-deadline.json").exists()
    assert not (tmp_path / "inflight/chat-deadline.json").exists()


@pytest.mark.parametrize("attempts", [0, 99])
def test_a_clock_that_dies_after_selection_types_no_expired_prompt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, attempts: int,
) -> None:
    # Selection judges the inbox once, then earlier prompts type
    # before a later item gets its turn. A clock that dies in that
    # window must stop the drain: the epoch typed this prompt an
    # hour late, and filed the spent one as possibly submitted.
    real_ns = time.time_ns
    enqueue(str(tmp_path), "first prompt", message_id="a-first")
    enqueue(str(tmp_path), "placeholder", message_id="b-expired")
    path = tmp_path / "inbox/b-expired.json"
    document = json.loads(path.read_text())
    document.update({"text": "too late", "delivery_attempts": attempts,
                     "not_after": real_ns() // 1_000_000 - 3_600_000})
    path.write_text(json.dumps(document))
    dead = False

    def clock() -> int:
        if dead:
            raise OSError("clock_gettime failed")
        return real_ns()

    monkeypatch.setattr(time, "time_ns", clock)
    pane = _Pane()
    original = pane.prompt_agent

    def prompt_agent(pane_id: str, text: str) -> None:
        nonlocal dead
        original(pane_id, text)
        dead = True

    pane.prompt_agent = prompt_agent  # type: ignore[method-assign]
    with pytest.raises(OSError, match="clock_gettime"):
        drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == ["first prompt"]
    assert path.exists()
    assert not (tmp_path / "failed/b-expired.json").exists()
    assert not (tmp_path / "processed/b-expired.json").exists()


def test_a_clock_that_dies_at_the_last_look_types_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The last look before typing catches a deadline that passed
    # while the barrier and claim ran, and no stamp protects it,
    # since inflight_at is already durable when it asks.
    import agentctl.agent as agent_module

    start = time.time_ns() // 1_000_000
    state = {"now": start, "dead": False}

    def ns() -> int:
        if state["dead"]:
            raise OSError("clock_gettime failed")
        return int(state["now"]) * 1_000_000

    def secs() -> float:
        if state["dead"]:
            raise OSError("clock_gettime failed")
        return int(state["now"]) / 1000.0

    monkeypatch.setattr(time, "time_ns", ns)
    monkeypatch.setattr(time, "time", secs)
    enqueue(str(tmp_path), "too late by typing time", message_id="m1")
    original_recover = agent_module._recover_inflight
    original_claim = agent_module._take_claim_lock

    def recover(*args: object, **kwargs: object) -> object:
        result = original_recover(*args, **kwargs)  # type: ignore[arg-type]
        path = tmp_path / "inbox/m1.json"
        document = json.loads(path.read_text())
        document["not_after"] = start + 10_000
        path.write_text(json.dumps(document))
        return result

    def claim(*args: object, **kwargs: object) -> object:
        result = original_claim(*args, **kwargs)  # type: ignore[arg-type]
        state["now"] = start + 20_000
        state["dead"] = True
        return result

    monkeypatch.setattr(agent_module, "_recover_inflight", recover)
    monkeypatch.setattr(agent_module, "_take_claim_lock", claim)
    pane = _Pane()
    with pytest.raises(OSError, match="clock_gettime"):
        drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == []
    assert (tmp_path / "inflight/m1.json").exists()
    # The raised reading closed its claim, so this same process can
    # recover the barrier instead of reporting a clean empty result
    # over work its own flock is hiding.
    state["dead"] = False
    monkeypatch.setattr(agent_module, "_recover_inflight", original_recover)
    monkeypatch.setattr(agent_module, "_take_claim_lock", original_claim)
    again = drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == []
    assert again.quarantined == ("m1",)
    assert not (tmp_path / "inflight/m1.json").exists()


def test_a_failed_unlock_after_the_last_look_keeps_no_claim(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The bridge catches OSError and keeps polling, so a claim this
    # process still holds would hide the barrier from its own
    # recovery and report a clean empty result over stuck work.
    import agentctl.agent as agent_module

    enqueue(str(tmp_path), "hello", message_id="m1")
    original_claim = agent_module._take_claim_lock
    real_flock = fcntl.flock
    armed = False

    def claim(*args: object, **kwargs: object) -> object:
        nonlocal armed
        result = original_claim(*args, **kwargs)  # type: ignore[arg-type]
        armed = True
        return result

    def flock(descriptor: int, operation: int) -> None:
        nonlocal armed
        if armed and operation == fcntl.LOCK_UN:
            armed = False
            raise OSError(errno.EIO, "injected LOCK_UN failure")
        real_flock(descriptor, operation)

    monkeypatch.setattr(agent_module, "_take_claim_lock", claim)
    monkeypatch.setattr(fcntl, "flock", flock)
    pane = _Pane()
    with pytest.raises(OSError, match="LOCK_UN"):
        drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == []
    assert (tmp_path / "inflight/m1.json").exists()
    assert not agent_module._claim_owner_alive(str(tmp_path / "inflight"), "m1.json")
    again = drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert again.quarantined == ("m1",)
    assert pane.runs == []


def test_a_signal_at_the_retake_close_isnt_a_bad_descriptor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The flag clears before the close, so a shutdown that lands as
    # the close returns reaches the caller. The other order sent
    # the outer handler after a number this process no longer owns,
    # turning the signal into EBADF or closing a reused file.
    import agentctl.agent as agent_module
    from agentctl.chat import _ServiceTerminated

    enqueue(str(tmp_path), "hello", message_id="m1")
    original_claim = agent_module._take_claim_lock
    real_close = os.close
    claim: list[int] = []

    def take(*args: object, **kwargs: object) -> object:
        result = original_claim(*args, **kwargs)  # type: ignore[arg-type]
        if isinstance(result, int):
            claim.append(result)
        return result

    def close(descriptor: int) -> None:
        real_close(descriptor)
        if claim and descriptor == claim[0]:
            claim.clear()
            raise _ServiceTerminated()

    monkeypatch.setattr(agent_module, "_take_claim_lock", take)
    monkeypatch.setattr(os, "close", close)
    pane = _Pane()
    with pytest.raises(_ServiceTerminated):
        drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == ["hello"]


def _queued_document(tmp_path: Path, message_id: str) -> None:
    enqueue(str(tmp_path), "placeholder", message_id=message_id)
    path = tmp_path / f"inbox/{message_id}.json"
    document = json.loads(path.read_text())
    document.update({
        "text": "Sent 2026.10.07:08:45 EDT. The user's request.",
        "sent_at": "2026-10-07T12:45:00Z",
        "opening": "Sent 2026.10.07:08:45 EDT. ",
    })
    path.write_text(json.dumps(document))


def _target() -> Target:
    return Target(pane_id="w1:p1", session_agent="codex", session_value="session-1",
                  expected_agent="codex", expected_workspace="acme", expected_cwd="/work")


def test_the_service_shutdown_signal_is_not_swallowed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl.chat import _ServiceTerminated

    _queued_document(tmp_path, "chat-stopping")

    def stopping() -> int:
        raise _ServiceTerminated()

    monkeypatch.setattr(time, "time_ns", stopping)
    pane = _Pane()
    with pytest.raises(_ServiceTerminated):
        drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == []
    assert (tmp_path / "inbox/chat-stopping.json").exists()
    assert not (tmp_path / "inflight/chat-stopping.json").exists()


def test_the_delay_is_read_after_the_in_flight_write(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # 119 seconds old before the drain's durable writes, which then take ten minutes.
    _queued_document(tmp_path, "chat-slow-write")
    clock = [at(MORNING + 119)]
    monkeypatch.setattr(time, "time_ns", lambda: clock[0])
    import agentctl.agent as agent_module

    original = agent_module._atomic_json

    def slow(path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None) -> None:
        original(path, document, max_artifact_bytes=max_artifact_bytes)
        if "inflight" in path:
            clock[0] += 600 * 1_000_000_000

    monkeypatch.setattr(agent_module, "_atomic_json", slow)
    pane = _Pane()
    drain(cast(HerdrClient, pane), _target(), str(tmp_path))
    assert pane.runs == ["Sent 2026.10.07:08:45 EDT, delivered 11 min later. The user's request."]


def test_a_prompt_the_rust_bridge_queued_is_retimed_when_python_types_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The document as the Rust enqueue writes it, 30 seconds after the message was created.
    enqueue(str(tmp_path), "placeholder", message_id="chat-retimed")
    path = tmp_path / "inbox/chat-retimed.json"
    document = json.loads(path.read_text())
    document.update({
        "text": "Sent 2026.10.07:08:45 EDT. The user's request.",
        "sent_at": "2026-10-07T12:45:00Z",
        "opening": "Sent 2026.10.07:08:45 EDT. ",
    })
    path.write_text(json.dumps(document))
    monkeypatch.setattr(time, "time_ns", lambda: at(MORNING + 72 * 60))
    pane = _Pane()
    target = Target(pane_id="w1:p1", session_agent="codex", session_value="session-1",
                    expected_agent="codex", expected_workspace="acme", expected_cwd="/work")
    result = drain(cast(HerdrClient, pane), target, str(tmp_path))
    assert result.delivered == ("chat-retimed",)
    assert pane.runs == ["Sent 2026.10.07:08:45 EDT, delivered 1 h 12 min later. The user's request."]


def test_retime_replaces_the_header_field_in_the_first_line() -> None:
    # #707 chat-prompt-anatomy: the time is a `sent:` field of the header line, and the compiled
    # bridge records that field as the opening.
    queued = ("[from Ada via slack #team · sent: 2026.10.07:08:45 EDT · reply: <CHAT_REPLY_007>]\n\n"
              "<chat_message>\nsent: 2026.10.07:08:45 EDT\n</chat_message>")
    recorded = "sent: 2026.10.07:08:45 EDT"
    assert (prompt_time.retime(queued, "2026-10-07T12:45:00Z", recorded, at(MORNING + 72 * 60))
            == "[from Ada via slack #team · sent: 2026.10.07:08:45 EDT, delivered 1 h 12 min later"
               " · reply: <CHAT_REPLY_007>]\n\n<chat_message>\nsent: 2026.10.07:08:45 EDT\n</chat_message>")
    assert prompt_time.field("2026-10-07T12:45:00Z", at(MORNING)) == recorded
    # A field that is not in the first line is not retimed: the text is typed as stored.
    moved = "[from Ada via slack #team]\nsent: 2026.10.07:08:45 EDT"
    assert prompt_time.retime(moved, "2026-10-07T12:45:00Z", recorded, at(MORNING)) == moved
    # A sender whose name reads like the field is not taken for it: only a field after a separator is.
    lookalike = "[from sent: 2026.10.07:08:45 EDT via slack #team · sent: 2026.10.07:08:45 EDT]"
    assert (prompt_time.retime(lookalike, "2026-10-07T12:45:00Z", recorded, at(MORNING + 72 * 60))
            == "[from sent: 2026.10.07:08:45 EDT via slack #team · sent: 2026.10.07:08:45 EDT,"
               " delivered 1 h 12 min later]")
