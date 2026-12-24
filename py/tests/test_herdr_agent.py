"""Focused contract tests for the shared interactive-agent queue."""

from __future__ import annotations

import errno
import fcntl
import json
import os
import stat
import threading
from pathlib import Path
from typing import cast

import pytest

from agentctl import __version__
from agentctl import cli as primary_cli
import agentctl.agent as agent_api
from agentctl.agent import Target, drain, enqueue, read, send, status
from agentctl.agent import QueueResult
import agentctl.legacy_cli as agent_cli
from agentctl.client import AgentPaneInfo, CustomProcessIdentity, HerdrClient, Pane
from agentctl.submission import SubmissionReceipt
from agentctl.errors import AgentDeliveryError, AgentPending, AgentPossiblySubmitted, HerdrUnavailable


def test_agent_cli_version(capsys: pytest.CaptureFixture[str]) -> None:
    with pytest.raises(SystemExit) as exc_info:
        agent_cli.main(["--version"])
    assert exc_info.value.code == 0
    assert capsys.readouterr().out == f"herdr-agent {__version__}\n"


def test_agent_cli_userguide_option(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(agent_cli, "_guide", lambda: 0)
    assert agent_cli.main(["--userguide"]) == 0


def test_agent_cli_bare_invocation_is_a_successful_orientation(
    capsys: pytest.CaptureFixture[str],
) -> None:
    assert agent_cli.main([]) == 0
    captured = capsys.readouterr()
    assert "send" in captured.out
    assert "--session" in captured.out
    assert captured.err == ""


@pytest.mark.parametrize(
    "arguments",
    [
        ["status", "--pane", "p", "--ready-timeout", "nan"],
        ["status", "--pane", "p", "--working-timeout", "inf"],
        ["status", "--pane", "p", "--ready-timeout", "31536001"],
    ],
)
def test_agent_cli_rejects_nonfinite_or_excessive_waits(arguments: list[str]) -> None:
    with pytest.raises(SystemExit) as exc_info:
        agent_cli.main(arguments)
    assert exc_info.value.code == 2


@pytest.mark.parametrize(
    "arguments",
    [
        ["status", "--pane", "--help"],
        ["status", "--pane", "--version"],
        ["status", "--pane", "--queue", "state"],
        ["status", "--lines", "1_0"],
        ["status", "--lines", "١٢"],
        ["status", "--lines", "1000001"],
        ["status", "--ready-timeout", "1_0"],
        ["status", "--ready-timeout", "١.0"],
    ],
)
def test_agent_cli_rejects_stolen_options_and_non_ascii_or_unbounded_numbers(
    arguments: list[str],
) -> None:
    with pytest.raises(SystemExit) as exc_info:
        agent_cli.main(arguments)
    assert exc_info.value.code == 2


def test_agent_cli_accepts_documented_ascii_numeric_forms() -> None:
    args = agent_cli._parser().parse_intermixed_args(
        ["status", "--pane=p", "--ready-timeout=.5", "--lines=00017"]
    )
    assert args.ready_timeout == 0.5
    assert args.lines == 17


class FakeAgentHerdr:
    def __init__(self, states: list[str] | None = None) -> None:
        self.states = states or ["idle"]
        self.index = 0
        self.runs: list[str] = []
        self.waits: list[tuple[str, str, int]] = []
        self.workspace = "acme"
        self.cwd = "/work/mtg"
        self.agent: str | None = "codex"
        self.session_agent: str | None = "codex"
        self.session: str | None = "session-1"
        #: Claim-time recipient pin fields (#1596 readback-composer-raw-clients);
        #: no process by default, so ordinary cases anchor on the session.
        self.terminal: str | None = None
        self.harness_pid: int | None = None
        self.read_text = "agent transcript\n"
        self.run_entered = threading.Event()
        self.run_release: threading.Event | None = None
        self.receipt: SubmissionReceipt | None = None
        self.working_proves = False

    def panes(self, workspace_id: str | None = None) -> tuple[Pane, ...]:
        del workspace_id
        return (Pane("w1:p1", "w1:t1", "w1"),)

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        assert pane_id == "w1:p1"
        state = self.states[min(self.index, len(self.states) - 1)]
        self.index += 1
        return AgentPaneInfo(pane_id, "w1", self.cwd, self.agent, state,
                             self.session_agent, self.session, terminal_id=self.terminal)

    def harness_identity(self, pane_id: str, kind: str) -> CustomProcessIdentity | None:
        assert pane_id == "w1:p1"
        if self.harness_pid is None:
            return None
        return CustomProcessIdentity(
            version=1, boot_id="00000000-0000-0000-0000-000000000000",
            pid=self.harness_pid, starttime_ticks=self.harness_pid,
            executable_device=5, executable_inode=6)

    def verify_harness_identity(self, pane_id: str, expected: CustomProcessIdentity) -> bool:
        assert pane_id == "w1:p1"
        return self.harness_pid == expected.pid

    def workspace_label(self, workspace_id: str) -> str:
        assert workspace_id == "w1"
        return self.workspace

    def prompt_agent(self, pane_id: str, text: str) -> SubmissionReceipt | None:
        assert pane_id == "w1:p1"
        self.run_entered.set()
        if self.run_release is not None:
            assert self.run_release.wait(5)
        self.runs.append(text)
        return self.receipt

    def working_wait_proves_printed(self) -> bool:
        return self.working_proves

    def wait_agent_status(self, pane_id: str, state: str, timeout_ms: int) -> None:
        self.waits.append((pane_id, state, timeout_ms))
        if state != "working":
            raise AssertionError(state)

    def read(self, pane_id: str, *, source: str, lines: int) -> str:
        if source == "visible":
            assert pane_id == "w1:p1" and lines == 200
            return ""  # This legacy fake has no rendered composer.
        # 17 is the read command's tail; 4000 is the transcript proof's
        # scrollback tail (#2874/#2875).
        assert pane_id == "w1:p1" and source in ("recent-unwrapped", "recent") and lines in (17, 4000)
        return self.read_text


def client(fake: FakeAgentHerdr) -> HerdrClient:
    return cast(HerdrClient, fake)


def target(**changes: str) -> Target:
    values = {
        "pane_id": "w1:p1", "session_agent": "codex", "session_value": "session-1",
        "expected_agent": "codex", "expected_workspace": "acme", "expected_cwd": "/work/mtg",
    }
    values.update(changes)
    return Target(**values)


def test_deleted_pane_cwd_matches_only_its_recorded_directory(tmp_path: Path) -> None:
    # #2342 agentctl-deleted-cwd-pane-identity: the kernel suffix is one
    # exact, directional spelling, never a general directory comparison.
    base = tmp_path.resolve()
    fake = FakeAgentHerdr()

    def resolve(reported: str, recorded: Path | str) -> AgentPaneInfo:
        fake.cwd = reported
        return agent_api.resolve_target(
            client(fake), target(expected_cwd=str(recorded)))

    def refused(reported: str, recorded: Path | str) -> str:
        with pytest.raises(AgentDeliveryError) as error:
            resolve(reported, recorded)
        return str(error.value)

    work = base / "work"
    work.mkdir()
    work.rmdir()
    deleted = f"{work} (deleted)"
    assert resolve(deleted, work).cwd == deleted
    # Recreating the directory does not move the live process into it.
    work.mkdir()
    assert resolve(deleted, work).cwd == deleted
    assert "cwd is" in refused(f"{base / 'other'} (deleted)", work)

    literal = Path(deleted)
    literal.mkdir()
    assert "cwd is" in refused(deleted, work)
    assert resolve(deleted, literal).cwd == deleted
    double = f"{deleted} (deleted)"
    assert "cwd is" in refused(double, work)
    literal.rmdir()
    # One level is stripped, so a deleted literal directory still matches.
    assert resolve(double, literal).cwd == double
    literal.symlink_to(base / "missing-target")
    assert "cwd is" in refused(deleted, work)
    literal.unlink()

    plain = base / "plain"
    plain.write_text("not a directory\n")
    # Only not-found proves the suffixed path absent; ENOTDIR fails closed.
    assert "cwd is" in refused(f"{plain}/child (deleted)", f"{plain}/child")
    assert "cwd is" in refused(f"{work} (deleted) ", work)
    assert "cwd is" in refused(" (deleted)", ".")

    work.rmdir()
    fake.workspace = "other"
    assert "workspace is" in refused(deleted, work)
    fake.workspace = "acme"
    fake.agent = "claude"
    assert "agent is" in refused(deleted, work)
    fake.agent = "codex"
    fake.session = "other"
    assert "found 0" in refused(deleted, work)


@pytest.mark.parametrize("proof", ["receipt", "working", "none"])
def test_drain_stamps_only_a_proved_submission(tmp_path: Path, proof: str) -> None:
    """#2615 chat-receipt-reaction-missing: the processed record carries the
    verified-submission proof for a reader that was not this drainer, and a
    lifecycle wait that proved nothing leaves no stamp."""
    fake = FakeAgentHerdr()
    if proof == "receipt":
        fake.receipt = SubmissionReceipt("enter", 1, 0.1, "composer cleared")
    elif proof == "working":
        fake.working_proves = True
    enqueue(str(tmp_path), "a prompt", message_id="chat-proof")
    result = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert result.delivered == ("chat-proof",)
    document = json.loads((tmp_path / "processed/chat-proof.json").read_text())
    if proof == "none":
        assert "verified_submission" not in document
    else:
        assert document["verified_submission"] is True


@pytest.mark.parametrize("proof", ["printed", "unconfirmed"])
def test_plain_drain_process_swap_during_the_write_is_quarantined(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, proof: str,
) -> None:
    # #1596 readback-composer-raw-clients: a replacement keeps the pane,
    # terminal, and session, and changes only the harness process. A
    # printed receipt and a passing working wait cannot credit it.
    fake = FakeAgentHerdr()
    fake.terminal, fake.harness_pid = "term-1", 300

    def swap_then_write(pane_id: str, text: str) -> SubmissionReceipt | None:
        assert pane_id == "w1:p1"
        fake.harness_pid = 999
        fake.runs.append(text)
        if proof == "printed":
            return SubmissionReceipt(
                "Enter", 1, 0.1, "prompt text appeared above the composer")
        return None

    monkeypatch.setattr(fake, "prompt_agent", swap_then_write)
    enqueue(str(tmp_path), "for the original program", message_id="swapped")
    result = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert fake.runs == ["for the original program"]
    if proof == "unconfirmed":
        assert fake.waits  # the working wait itself succeeded
    assert result.delivered == () and result.quarantined == ("swapped",)
    document = json.loads((tmp_path / "failed/swapped.json").read_text())
    assert document["possibly_submitted"] is True
    assert not list((tmp_path / "processed").glob("*.json"))


@pytest.mark.parametrize("changed", ["session", "terminal"])
def test_plain_drain_recipient_change_during_the_write_is_quarantined(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, changed: str,
) -> None:
    # #1596 readback-composer-raw-clients: without a process the reported
    # session anchors the pin, and a pinned terminal must hold either way.
    fake = FakeAgentHerdr()
    fake.terminal = "term-1"
    fake.harness_pid = 300 if changed == "terminal" else None

    def change_then_write(pane_id: str, text: str) -> SubmissionReceipt:
        if changed == "session":
            fake.session = "session-2"
        else:
            fake.terminal = "term-2"
        fake.runs.append(text)
        return SubmissionReceipt(
            "Enter", 1, 0.1, "prompt text appeared above the composer")

    monkeypatch.setattr(fake, "prompt_agent", change_then_write)
    enqueue(str(tmp_path), "for the original program", message_id="changed")
    result = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert fake.runs == ["for the original program"]
    assert result.delivered == () and result.quarantined == ("changed",)


def test_plain_drain_process_anchor_allows_a_session_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1596 readback-composer-raw-clients: a slash clear may change the
    # session in the same pinned process.
    fake = FakeAgentHerdr()
    fake.terminal, fake.harness_pid = "term-1", 300

    def clear_then_write(pane_id: str, text: str) -> SubmissionReceipt:
        fake.session = "session-2"
        fake.runs.append(text)
        return SubmissionReceipt(
            "Enter", 1, 0.1, "prompt text appeared above the composer")

    monkeypatch.setattr(fake, "prompt_agent", clear_then_write)
    enqueue(str(tmp_path), "/clear", message_id="cleared")
    result = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert result.delivered == ("cleared",) and fake.runs == ["/clear"]


def test_plain_drain_swap_before_the_write_stays_pending_untyped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1596 readback-composer-raw-clients: the pre-write recheck catches a
    # swap after the claim-time pin, so nothing is typed.
    fake = FakeAgentHerdr()
    fake.terminal, fake.harness_pid = "term-1", 300
    real_identity = fake.harness_identity

    def pin_then_swap(pane_id: str, kind: str) -> CustomProcessIdentity | None:
        identity = real_identity(pane_id, kind)
        fake.harness_pid = 999
        return identity

    monkeypatch.setattr(fake, "harness_identity", pin_then_swap)
    enqueue(str(tmp_path), "never typed", message_id="pre-swap")
    result = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert fake.runs == [] and result.pending == ("pre-swap",)
    assert result.outcome == "pending" and (tmp_path / "inbox/pre-swap.json").is_file()


@pytest.mark.parametrize("changed", ["harness", "session"])
def test_plain_drain_swap_between_readiness_and_capture_stays_pending_untyped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, changed: str,
) -> None:
    # #1596 readback-composer-raw-clients: harness_identity ignores the
    # kind it is handed, so a swap after readiness captures the
    # replacement process itself. The pre-typing check must therefore
    # still match the readiness harness and session, even with a
    # process anchor; only after typing may the process stand alone.
    fake = FakeAgentHerdr()
    fake.terminal, fake.harness_pid = "term-1", 300
    real_identity = fake.harness_identity

    def swap_then_capture(pane_id: str, kind: str) -> CustomProcessIdentity | None:
        fake.harness_pid = 999  # the process this capture pins
        if changed == "harness":
            fake.agent = "claude"
        else:
            fake.session = "session-2"
        return real_identity(pane_id, kind)

    monkeypatch.setattr(fake, "harness_identity", swap_then_capture)
    enqueue(str(tmp_path), "never typed", message_id="capture-swap")
    result = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert fake.runs == [] and result.pending == ("capture-swap",)
    assert "recipient check failed before typing" in (result.blocked or "")
    assert (tmp_path / "inbox/capture-swap.json").is_file()


def test_recipient_changed_filing_is_not_verified_by_the_replacement_later(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1596 readback-composer-raw-clients: the recipient change is
    # durable, so the next drain's reclassification cannot credit the
    # copy the replacement shows above its composer. It is not a
    # probable misroute either: the swap may have followed the
    # original taking the prompt, so non-arrival is not proved and a
    # same-id resend is never invited to duplicate it.
    fake = FakeAgentHerdr()
    fake.terminal, fake.harness_pid = "term-1", 300
    screen = ["»\n\n  GPT default · /work/project\n"]

    def read(pane_id: str, *, source: str, lines: int) -> str:
        assert pane_id == "w1:p1"
        return screen[0]

    def swap_then_write(pane_id: str, text: str) -> SubmissionReceipt:
        fake.harness_pid = 999
        fake.runs.append(text)
        screen[0] = f"› {text}\n\n»\n\n  GPT default · /work/project\n"
        return SubmissionReceipt(
            "Enter", 1, 0.1, "prompt text appeared above the composer")

    monkeypatch.setattr(fake, "read", read)
    monkeypatch.setattr(fake, "prompt_agent", swap_then_write)
    enqueue(str(tmp_path), "for the original program", message_id="swapped")
    first = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert first.quarantined == ("swapped",)
    document = json.loads((tmp_path / "failed/swapped.json").read_text())
    assert document["recipient_changed"] is True
    assert "probable_misroute" not in document
    assert document["reached_target"] == "unproven"
    assert document["reached_pane"] == "yes"  # no blind resend for old readers
    second = drain(client(fake), target(), str(tmp_path), ready_timeout=0)
    assert second.delivered == () and fake.runs == ["for the original program"]
    assert (tmp_path / "failed/swapped.json").is_file()
    assert not list((tmp_path / "processed").glob("*.json"))
    # Its absence later proves no non-arrival either: a same-id resend
    # stays unproven instead of requeueing a possible duplicate.
    screen[0] = "»\n\n  GPT default · /work/project\n"
    with pytest.raises(AgentPossiblySubmitted, match="unproven"):
        send(client(fake), target(), str(tmp_path), "for the original program",
             message_id="swapped")
    assert fake.runs == ["for the original program"]
    assert (tmp_path / "failed/swapped.json").is_file()


def test_plain_drain_without_an_anchor_refuses_before_typing(tmp_path: Path) -> None:
    # #1596 readback-composer-raw-clients: no process and no reported
    # session, as a managed unanchored record, means no input.
    fake = FakeAgentHerdr()
    fake.session = None
    enqueue(str(tmp_path), "never typed", message_id="unanchored")
    result = drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path), ready_timeout=0)
    assert fake.runs == [] and result.pending == ("unanchored",)
    assert "no harness process or reported session" in (result.blocked or "")


def test_enqueue_artifact_limit_counts_serialized_bytes_before_temporary_write(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr("agentctl.agent.time.time", lambda: 123.0)
    text = "\x00😀\"\\" * 100
    expected = (json.dumps({
        "id": "bounded", "text": text, "queued_at": 123.0, "delivery_attempts": 0,
        "send_kind": "ordinary",
    }, indent=2, sort_keys=True) + "\n").encode("utf-8")

    def unexpected_temporary(*args: object, **kwargs: object) -> None:
        raise AssertionError("oversized JSON must be rejected before any temporary file is opened")

    with monkeypatch.context() as scoped:
        scoped.setattr("agentctl.agent.tempfile.NamedTemporaryFile", unexpected_temporary)
        with pytest.raises(AgentDeliveryError, match="exceeding max_artifact_bytes"):
            enqueue(str(tmp_path), text, message_id="bounded", max_artifact_bytes=len(expected) - 1)
    assert list((tmp_path / "inbox").iterdir()) == []
    assert enqueue(str(tmp_path), text, message_id="bounded", max_artifact_bytes=len(expected)) == "bounded"
    assert (tmp_path / "inbox/bounded.json").read_bytes() == expected


def test_bounded_drain_refuses_open_artifact_growth_before_prompt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    fake = FakeAgentHerdr()
    limit = 4096
    enqueue(str(tmp_path), "bounded prompt", message_id="growing",
            max_artifact_bytes=limit)
    artifact = tmp_path / "inbox" / "growing.json"
    original_read = os.read
    grew = False

    def grow_after_first_read(descriptor: int, count: int) -> bytes:
        nonlocal grew
        block = original_read(descriptor, count)
        try:
            opened = os.readlink(f"/proc/self/fd/{descriptor}")
        except OSError:
            opened = ""
        if not grew and opened == str(artifact):
            grew = True
            append = os.open(artifact, os.O_WRONLY | os.O_APPEND)
            try:
                os.write(append, b"x" * (limit + 1))
            finally:
                os.close(append)
        return block

    monkeypatch.setattr(os, "read", grow_after_first_read)
    with pytest.raises(AgentDeliveryError, match="exceeds max_artifact_bytes"):
        drain(client(fake), target(), str(tmp_path), ready_timeout=0,
              max_artifact_bytes=limit)
    assert grew and fake.runs == []


@pytest.mark.parametrize("limit", [0, -1, True, 1.5])
def test_queue_rejects_invalid_artifact_limits_without_creating_queue(tmp_path: Path, limit: object) -> None:
    root = tmp_path / "queue"
    with pytest.raises(AgentDeliveryError, match="positive integer"):
        enqueue(str(root), "prompt", max_artifact_bytes=cast(int, limit))
    with pytest.raises(AgentDeliveryError, match="positive integer"):
        drain(client(FakeAgentHerdr()), target(), str(root), max_artifact_bytes=cast(int, limit))
    assert not root.exists()


@pytest.mark.parametrize("error_text", ["\x00" * 9000, "é" * 9000, "😀" * 9000])
def test_bounded_pending_diagnostics_fit_update_reservation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, error_text: str,
) -> None:
    fake = FakeAgentHerdr()

    def unavailable(_pane_id: str) -> AgentPaneInfo:
        raise HerdrUnavailable(error_text)

    monkeypatch.setattr(fake, "pane_info", unavailable)
    text = "multiline\n\x00😀"
    limit = agent_api.queue_artifact_reservation_bytes(text, message_id="bounded")
    enqueue(str(tmp_path), text, message_id="bounded", max_artifact_bytes=limit)
    original_size = (tmp_path / "inbox/bounded.json").stat().st_size
    result = drain(client(fake), target(), str(tmp_path), max_artifact_bytes=limit)
    assert result.outcome == "pending"
    assert result.blocked == error_text.encode("utf-8")[:agent_api.QUEUE_ERROR_MAX_BYTES].decode("utf-8")
    assert len(result.blocked.encode("utf-8")) == agent_api.QUEUE_ERROR_MAX_BYTES
    artifact = tmp_path / "inbox/bounded.json"
    document = json.loads(artifact.read_text())
    assert document["delivery_error"] == result.blocked
    assert len(document["delivery_error"].encode("utf-8")) <= agent_api.QUEUE_ERROR_MAX_BYTES
    assert document["text"] == text
    assert document["delivery_attempts"] == 0
    assert artifact.stat().st_size <= limit
    assert artifact.stat().st_size <= original_size + agent_api.QUEUE_UPDATE_MAX_BYTES
    assert fake.runs == []


@pytest.mark.parametrize("bounded", [False, True])
def test_failed_diagnostics_and_sidecar_are_capped_only_for_bounded_callers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, bounded: bool,
) -> None:
    fake = FakeAgentHerdr()
    error_text = "\x00" * 9000

    def unavailable(_pane_id: str, _state: str, _timeout: int) -> None:
        raise HerdrUnavailable(error_text)

    monkeypatch.setattr(fake, "wait_agent_status", unavailable)
    text = "at most once"
    limit = agent_api.queue_artifact_reservation_bytes(text, message_id="bounded") if bounded else None
    with pytest.raises(AgentPossiblySubmitted) as failure:
        send(client(fake), target(), str(tmp_path), text, message_id="bounded", max_artifact_bytes=limit)
    artifact = tmp_path / "failed/bounded.json"
    sidecar = tmp_path / "failed/bounded.json.error"
    document = json.loads(artifact.read_text())
    metadata = json.loads(sidecar.read_text())
    if bounded:
        assert limit is not None
        assert len(str(failure.value).encode("utf-8")) == agent_api.QUEUE_ERROR_MAX_BYTES
        assert len(document["delivery_error"].encode("utf-8")) <= agent_api.QUEUE_ERROR_MAX_BYTES
        assert len(metadata["error"].encode("utf-8")) <= agent_api.QUEUE_ERROR_MAX_BYTES
        assert artifact.stat().st_size <= limit
        assert sidecar.stat().st_size <= min(limit, agent_api.QUEUE_ERROR_SIDECAR_MAX_BYTES)
    else:
        assert error_text in str(failure.value)
        assert document["delivery_error"].endswith(error_text)
        assert metadata["error"].endswith(error_text)
    assert fake.runs == [text]
    restarted = FakeAgentHerdr()
    drain(client(restarted), target(), str(tmp_path), max_artifact_bytes=limit)
    assert restarted.runs == []


@pytest.mark.parametrize("bounded", [False, True])
def test_pending_send_caps_entire_exception_only_for_bounded_callers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, bounded: bool,
) -> None:
    fake = FakeAgentHerdr()
    error_text = "x" * 9000

    def unavailable(_pane_id: str) -> AgentPaneInfo:
        raise HerdrUnavailable(error_text)

    monkeypatch.setattr(fake, "pane_info", unavailable)
    text = "pending prompt"
    limit = agent_api.queue_artifact_reservation_bytes(text, message_id="bounded") if bounded else None
    with pytest.raises(AgentPending) as failure:
        send(client(fake), target(), str(tmp_path), text, message_id="bounded", max_artifact_bytes=limit)
    assert type(failure.value) is AgentPending
    if bounded:
        assert len(str(failure.value).encode("utf-8")) == agent_api.QUEUE_ERROR_MAX_BYTES
    else:
        assert str(failure.value).endswith(error_text)
    assert fake.runs == []


@pytest.mark.parametrize("bounded", [False, True])
def test_exhausted_head_caps_returned_diagnostic_only_for_bounded_callers(tmp_path: Path, bounded: bool) -> None:
    enqueue(str(tmp_path), "prompt", message_id="exhausted")
    artifact = tmp_path / "inbox/exhausted.json"
    document = json.loads(artifact.read_text())
    document.update({"id": "x" * 9000, "delivery_attempts": 1})
    artifact.write_text(json.dumps(document), encoding="utf-8")
    limit = 100000 if bounded else None
    result = drain(client(FakeAgentHerdr()), target(), str(tmp_path), max_attempts=1, max_artifact_bytes=limit)
    assert result.outcome == "pending"
    assert result.blocked is not None
    assert json.loads(artifact.read_text())["delivery_error"] == result.blocked
    if bounded:
        assert len(result.blocked.encode("utf-8")) == agent_api.QUEUE_ERROR_MAX_BYTES
    else:
        assert "x" * 9000 in result.blocked


@pytest.mark.parametrize("bounded", [False, True])
def test_binding_mismatch_caps_exception_only_for_bounded_callers(tmp_path: Path, bounded: bool) -> None:
    drain(client(FakeAgentHerdr()), target(), str(tmp_path))
    expected_workspace = "x" * 9000
    with pytest.raises(AgentDeliveryError) as failure:
        drain(
            client(FakeAgentHerdr()), target(expected_workspace=expected_workspace), str(tmp_path),
            max_artifact_bytes=100000 if bounded else None,
        )
    if bounded:
        assert len(str(failure.value).encode("utf-8")) == agent_api.QUEUE_ERROR_MAX_BYTES
    else:
        assert expected_workspace in str(failure.value)


def test_oversized_inflight_update_preserves_pending_artifact_before_submission(tmp_path: Path) -> None:
    text = "x" * 1000
    enqueue(str(tmp_path), text, message_id="bounded")
    artifact = tmp_path / "inbox/bounded.json"
    original = artifact.read_bytes()
    fake = FakeAgentHerdr()
    with pytest.raises(AgentDeliveryError, match="exceeding max_artifact_bytes"):
        drain(client(fake), target(), str(tmp_path), max_artifact_bytes=len(original))
    assert artifact.read_bytes() == original
    assert list((tmp_path / "inbox").iterdir()) == [artifact]
    assert list((tmp_path / "inflight").iterdir()) == []
    assert fake.runs == []


@pytest.mark.parametrize("confirmed", [False, True])
def test_oversized_post_submission_update_retains_inflight_barrier(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, confirmed: bool,
) -> None:
    monkeypatch.setattr("agentctl.agent.time.time", lambda: 123.0)
    text = "x" * 1000
    enqueue(str(tmp_path), text, message_id="bounded")
    document = json.loads((tmp_path / "inbox/bounded.json").read_text())
    document.update({"possibly_submitted": True, "delivery_state": "inflight", "inflight_at": 123.0,
                     # The barrier records the pre-typing baseline (#2874/#2875);
                     # the legacy fake renders no composer, so both legs are null.
                     "transcript_baseline": {"visible": None, "scrollback": None}})
    inflight_bytes = (json.dumps(document, indent=2, sort_keys=True) + "\n").encode("utf-8")
    fake = FakeAgentHerdr()

    def unavailable(_pane_id: str, _state: str, _timeout: int) -> None:
        raise HerdrUnavailable("confirmation unavailable")

    if not confirmed:
        monkeypatch.setattr(fake, "wait_agent_status", unavailable)
    with pytest.raises(AgentPossiblySubmitted, match="exceeding max_artifact_bytes") as failure:
        drain(client(fake), target(), str(tmp_path), max_artifact_bytes=len(inflight_bytes))
    artifact = tmp_path / "inflight/bounded.json"
    assert type(failure.value) is AgentPossiblySubmitted
    assert failure.value.outcome == "possibly_submitted"
    assert failure.value.message_id == "bounded"
    assert failure.value.artifact == str(artifact)
    assert artifact.read_bytes() == inflight_bytes
    assert list((tmp_path / "inflight").iterdir()) == [artifact]
    assert fake.runs == [text]
    restarted = FakeAgentHerdr()
    result = drain(client(restarted), target(), str(tmp_path), max_artifact_bytes=len(inflight_bytes))
    assert result.outcome == "possibly_submitted"
    assert (tmp_path / "failed/bounded.json").read_bytes() == inflight_bytes
    assert restarted.runs == []


def test_oversized_failure_sidecar_preserves_original_raw_artifact(tmp_path: Path) -> None:
    inbox, _inflight, _processed, failed = agent_api._prepare(str(tmp_path))
    source = Path(inbox) / "invalid.json"
    source.write_bytes(b"invalid")
    with pytest.raises(AgentDeliveryError, match="exceeding max_artifact_bytes"):
        agent_api._quarantine_raw(
            str(source), failed, outcome="invalid_message", error="\x00" * 9000, max_artifact_bytes=100,
        )
    assert source.read_bytes() == b"invalid"
    assert list(Path(inbox).iterdir()) == [source]
    assert list(Path(failed).iterdir()) == []
    limit = agent_api.QUEUE_ERROR_SIDECAR_MAX_BYTES
    assert agent_api._quarantine_raw(
        str(source), failed, outcome="invalid_message", error="\x00" * 9000, max_artifact_bytes=limit,
    ) == "invalid"
    assert list(Path(inbox).iterdir()) == []
    assert (Path(failed) / source.name).read_bytes() == b"invalid"
    sidecar = Path(failed) / f"{source.name}.error"
    assert sidecar.stat().st_size <= limit
    assert json.loads(sidecar.read_text())["outcome"] == "invalid_message"


def test_sidecar_disk_full_after_quarantine_keeps_raw_bytes_and_never_resubmits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    inbox, _inflight, _processed, failed = agent_api._prepare(str(tmp_path))
    source = Path(inbox) / "invalid.json"
    source.write_bytes(b"invalid")

    def disk_full(
        path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None,
    ) -> None:
        raise OSError(errno.ENOSPC, "injected full disk", path)

    with monkeypatch.context() as scoped:
        scoped.setattr(agent_api, "_atomic_json", disk_full)
        with pytest.raises(OSError) as failure:
            agent_api._quarantine_raw(
                str(source), failed, outcome="invalid_message", error="invalid JSON",
                max_artifact_bytes=agent_api.QUEUE_ERROR_SIDECAR_MAX_BYTES,
            )
    assert failure.value.errno == errno.ENOSPC
    destination = Path(failed) / source.name
    assert destination.read_bytes() == b"invalid"
    assert not Path(f"{destination}.error").exists()
    assert list(Path(inbox).iterdir()) == []
    restarted = FakeAgentHerdr()
    drain(client(restarted), target(), str(tmp_path), max_artifact_bytes=agent_api.QUEUE_ERROR_SIDECAR_MAX_BYTES)
    assert destination.read_bytes() == b"invalid"
    assert restarted.runs == []


def test_bounded_target_binding_rejects_oversized_record_before_write(tmp_path: Path) -> None:
    fake = FakeAgentHerdr()
    with pytest.raises(AgentDeliveryError, match="exceeding max_artifact_bytes"):
        drain(client(fake), target(), str(tmp_path), max_artifact_bytes=10)
    assert not (tmp_path / "target.json").exists()
    assert list(tmp_path.glob(".message.*")) == []
    assert fake.runs == []


def test_oversized_atomic_replacement_preserves_existing_bytes_without_temporary_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    artifact = tmp_path / "message.json"
    original = b'{"original":"untouched"}\n'
    artifact.write_bytes(original)

    def unexpected_temporary(*args: object, **kwargs: object) -> None:
        raise AssertionError("oversized replacement must be rejected before a temporary file is opened")

    monkeypatch.setattr("agentctl.agent.tempfile.NamedTemporaryFile", unexpected_temporary)
    with pytest.raises(AgentDeliveryError, match="exceeding max_artifact_bytes"):
        agent_api._atomic_json(str(artifact), {"text": "\x00" * 1000}, max_artifact_bytes=1000)
    assert artifact.read_bytes() == original
    assert list(tmp_path.glob(".message.*")) == []


def test_bounded_drain_preserves_oversized_existing_artifact_without_injection(tmp_path: Path) -> None:
    enqueue(str(tmp_path), "x" * 1000, message_id="bounded")
    artifact = tmp_path / "inbox/bounded.json"
    original = artifact.read_bytes()
    fake = FakeAgentHerdr()
    with pytest.raises(AgentDeliveryError, match="exceeds max_artifact_bytes"):
        drain(client(fake), target(), str(tmp_path), max_artifact_bytes=len(original) - 1)
    assert artifact.read_bytes() == original
    assert list((tmp_path / "inflight").iterdir()) == []
    assert list((tmp_path / "failed").iterdir()) == []
    assert fake.runs == []


def test_multiline_busy_then_idle_is_atomic_and_confirmed(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["working", "working", "idle"])
    text = "first line\nsecond line\nthird line"
    result = send(client(fake), target(), str(tmp_path), text, ready_timeout=1, sleep=lambda _s: None)
    assert fake.runs == [text]
    assert fake.waits == [("w1:p1", "working", 30000)]
    assert result.message_id in result.delivered


def test_busy_for_more_than_thirty_seconds_still_delivers_with_turn_sized_budget(tmp_path: object) -> None:
    # Session resolution reads the matching pane once while listing and once for final
    # validation, both before and after acquiring the canonical pane lock; the drain's
    # reclassification sweep resolves the target once more (#2875).
    fake = FakeAgentHerdr(["working", "working", "working", "working", "working", "working", "idle", "idle"])
    clock = {"now": 0.0}

    def monotonic() -> float:
        return clock["now"]

    def sleep(_seconds: float) -> None:
        clock["now"] += 31.0

    result = send(
        client(fake), target(), str(tmp_path), "after a normal turn",
        ready_timeout=900, sleep=sleep, monotonic=monotonic,
    )
    assert clock["now"] > 30
    assert result.delivered == (result.message_id,)


def test_a_deadline_reached_while_typing_does_not_cut_the_prompt(tmp_path: object) -> None:
    # #2874: the deadline ends a send's waits, never a prompt already being typed:
    # the paste and its verification finish first.
    fake = FakeAgentHerdr(["idle"])
    clock = {"now": 0.0}

    def monotonic() -> float:
        return clock["now"]

    def sleep(_seconds: float) -> None:
        clock["now"] += 5.0

    real_prompt = fake.prompt_agent

    def slow_prompt(pane_id: str, text: str) -> SubmissionReceipt | None:
        clock["now"] += 60.0  # the deadline passes mid-typing
        return real_prompt(pane_id, text)

    fake.prompt_agent = slow_prompt  # type: ignore[method-assign]
    result = send(
        client(fake), target(), str(tmp_path), "finish typing this",
        deadline=30, sleep=sleep, monotonic=monotonic,
    )
    assert clock["now"] > 30
    assert result.delivered == (result.message_id,)
    assert fake.runs == ["finish typing this"]


def test_an_enqueue_cancel_with_a_queued_copy_is_not_safe_to_retry(
    tmp_path: object, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2874: still_queued is computed from the queue's actual state for explicit
    # ids at every emitter, the enqueue-cancel ending included.
    from agentctl.errors import safe_to_retry, still_queued

    root = str(tmp_path)
    enqueue(root, "already queued", message_id="cancel-1")

    def cancelled_enqueue(*_args: object, **_kwargs: object) -> str:
        raise AgentDeliveryError("send gave up at its deadline waiting to lock queue delivery")

    monkeypatch.setattr(agent_api, "_enqueue", cancelled_enqueue)
    monkeypatch.setattr(agent_api, "existing_id", lambda *_a, **_k: None)
    fake = FakeAgentHerdr(["idle"])
    with pytest.raises(AgentPending) as failure:
        send(client(fake), target(), root, "already queued", message_id="cancel-1", deadline=0)
    assert still_queued(failure.value) is True
    assert safe_to_retry(failure.value) is False
    assert fake.runs == []


def test_done_is_submit_safe(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["done"])
    send(client(fake), target(), str(tmp_path), "from done")
    assert fake.runs == ["from done"]


def test_concurrent_senders_are_serialized_and_fifo(tmp_path: object) -> None:
    root = str(tmp_path)
    fake = FakeAgentHerdr(["idle"])
    fake.run_release = threading.Event()
    errors: list[BaseException] = []

    def invoke(text: str) -> None:
        try:
            send(client(fake), target(), root, text)
        except BaseException as exc:
            errors.append(exc)

    first = threading.Thread(target=invoke, args=("first",), daemon=True)
    second = threading.Thread(target=invoke, args=("second",), daemon=True)
    first.start()
    assert fake.run_entered.wait(5)
    second.start()
    second.join(0.05)
    assert second.is_alive()
    fake.run_release.set()
    first.join(5)
    second.join(5)
    assert errors == []
    assert fake.runs == ["first", "second"]


def test_distinct_queue_roots_serialize_one_shared_target(tmp_path: Path) -> None:
    fake = FakeAgentHerdr(["idle"])
    fake.run_release = threading.Event()
    errors: list[BaseException] = []

    def invoke(root: Path, text: str) -> None:
        try:
            send(client(fake), target(), str(root), text)
        except BaseException as exc:
            errors.append(exc)

    first = threading.Thread(target=invoke, args=(tmp_path / "queue-a", "from a"), daemon=True)
    second = threading.Thread(target=invoke, args=(tmp_path / "queue-b", "from b"), daemon=True)
    first.start()
    assert fake.run_entered.wait(5)
    second.start()
    second.join(0.05)
    assert second.is_alive(), "a different queue root must wait on the host-wide target lock"
    assert fake.runs == []
    fake.run_release.set()
    first.join(5)
    second.join(5)
    assert errors == []
    assert fake.runs == ["from a", "from b"]


def test_exact_pane_and_session_forms_share_one_target_lock(tmp_path: Path) -> None:
    fake = FakeAgentHerdr(["idle"])
    fake.run_release = threading.Event()
    errors: list[BaseException] = []
    pane_target = Target(pane_id="w1:p1")
    session_target = Target(session_agent="codex", session_value="session-1")

    def invoke(root: Path, selected: Target, text: str) -> None:
        try:
            send(client(fake), selected, str(root), text)
        except BaseException as exc:
            errors.append(exc)

    first = threading.Thread(
        target=invoke, args=(tmp_path / "pane-queue", pane_target, "from pane"), daemon=True
    )
    second = threading.Thread(
        target=invoke,
        args=(tmp_path / "session-queue", session_target, "from session"),
        daemon=True,
    )
    first.start()
    assert fake.run_entered.wait(5)
    second.start()
    second.join(0.05)
    assert second.is_alive(), "session targeting bypassed the resolved-pane lock"
    fake.run_release.set()
    first.join(5)
    second.join(5)
    assert errors == []
    assert not first.is_alive() and not second.is_alive()
    assert fake.runs == ["from pane", "from session"]


def test_host_target_locks_live_in_account_state_not_a_cleaned_temporary_directory() -> None:
    # The host's daily cleaner deletes files under these directories by modification time,
    # and a lock file is never written, so a held lock there was deleted once it was four days
    # old and a second sender locked a fresh file at the same path.
    import pwd

    host, legacy = agent_api._host_target_lock_roots()
    home = pwd.getpwuid(os.getuid()).pw_dir
    assert host == os.path.join(home, ".local", "state", "agentctl", "target-locks")
    for cleaned in ("/tmp", "/var/tmp", "/dev/shm"):
        assert not (host == cleaned or host.startswith(cleaned + "/")), host
    # Earlier editions keep the legacy name, so new editions must keep locking it too.
    assert legacy == f"/tmp/herdr-agent-target-locks-{os.getuid()}"


def test_a_relative_account_home_is_refused() -> None:
    # Senders started in different directories would resolve a relative home to different
    # lock files and stop excluding each other.
    with pytest.raises(AgentDeliveryError, match="not an absolute path"):
        agent_api._target_lock_root_under("relative-home")
    assert (
        agent_api._target_lock_root_under("/home/someone")
        == "/home/someone/.local/state/agentctl/target-locks"
    )


def test_a_lock_file_unlinked_while_waited_on_is_not_held(tmp_path: Path) -> None:
    # The cleaner unlinks the file while this sender waits on it, and a sender that takes only
    # the /tmp file then locks a fresh file at the same path. Taking the lock on the unlinked
    # file would let both senders in; this sender must contend on the new file.
    import fcntl

    path = str(tmp_path / "target.lock")
    replacement: list[int] = []
    waits = 0

    def wait(descriptor: int, lock_path: str) -> None:
        nonlocal waits
        waits += 1
        if waits == 1:
            os.unlink(lock_path)
            other = agent_api._open_private_lock(lock_path, "replacement lock")
            fcntl.flock(other, fcntl.LOCK_EX)
            replacement.append(other)
        else:
            with pytest.raises(BlockingIOError):
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            os.close(replacement.pop())
        fcntl.flock(descriptor, fcntl.LOCK_EX)

    held: list[int] = []
    try:
        agent_api._lock_current_file(path, "test target lock", held, wait)
        assert waits == 2 and len(held) == 1
        current, locked = os.stat(path), os.fstat(held[0])
        assert (current.st_dev, current.st_ino) == (locked.st_dev, locked.st_ino)
    finally:
        for descriptor in held:
            os.close(descriptor)


@pytest.mark.parametrize("failing", [0, 1], ids=["account-root", "legacy-root"])
def test_a_failed_acquisition_releases_every_file_it_locked(failing: int) -> None:
    # The descriptor belongs to the lock from the moment it is opened, so a failure after a
    # file is locked (here, in the wait itself) releases it instead of leaking a held lock that
    # would block every later sender for the life of the process.
    import fcntl

    name = "failed-acquisition"
    paths = agent_api._target_lock_paths(name)
    calls = 0

    def wait(descriptor: int, _path: str) -> None:
        nonlocal calls
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        if calls == failing:
            raise RuntimeError("injected failure after locking")
        calls += 1

    with pytest.raises(RuntimeError, match="injected failure"):
        agent_api._lock_target(name, "test target lock", wait)
    for path in paths:
        probe = agent_api._open_private_lock(path, "probe lock")
        try:
            fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(probe)


def test_a_lock_descriptor_is_owned_before_it_is_locked(tmp_path: Path) -> None:
    # Registering the descriptor can itself fail (MemoryError). If that happened after the
    # flock, the caller would never see the descriptor and a long-lived process that survives
    # the error would hold the lock forever. Registration must come first.
    import fcntl

    path = str(tmp_path / "target.lock")
    unregistered: list[int] = []

    class FailingRegistry(list[int]):
        def append(self, descriptor: int) -> None:
            unregistered.append(descriptor)
            raise MemoryError("injected registration failure")

    try:
        with pytest.raises(MemoryError):
            agent_api._lock_current_file(path, "test target lock", FailingRegistry())
        probe = agent_api._open_private_lock(path, "probe lock")
        try:
            fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(probe)
    finally:
        for descriptor in unregistered:
            os.close(descriptor)


@pytest.mark.parametrize(
    ("marker_age", "refreshed"),
    [(0, False), (60 * 60, True), (-24 * 60 * 60, True), (None, True)],
    ids=["fresh", "due", "future", "missing"],
)
def test_lock_files_are_refreshed_only_when_the_marker_is_due(
    tmp_path: Path, marker_age: int | None, refreshed: bool
) -> None:
    import time

    marker = tmp_path / agent_api._LEGACY_REFRESH_MARKER
    directory = tmp_path / "legacy"
    directory.mkdir()
    lock_file = directory / "idle.lock"
    lock_file.touch()
    stale = time.time() - 5 * 24 * 60 * 60
    os.utime(lock_file, (stale, stale))
    if marker_age is not None:
        marker.touch()
        marked = time.time() - marker_age
        os.utime(marker, (marked, marked))
    agent_api._refresh_lock_files_when_due(str(marker), str(directory))
    assert (lock_file.stat().st_mtime > time.time() - 60) is refreshed
    assert marker.exists()


def test_taking_a_target_lock_marks_every_lock_file_used() -> None:
    # The cleaner deletes by modification time, and only a file it sees as four days old. It
    # also deletes a file a moment after examining it, and a target no one sends to ages out,
    # so every /tmp file is refreshed, not only this target's.
    import time

    name = "marks-files-used"
    paths = (*agent_api._target_lock_paths(name), agent_api._target_lock_paths("an-idle-target")[1])
    stale = time.time() - 5 * 24 * 60 * 60
    for path in paths:
        os.close(agent_api._open_private_lock(path, "stale test lock"))
        os.utime(path, (stale, stale))
    # No refresh recorded yet, as on a host's first new-edition delivery.
    marker = os.path.join(os.path.dirname(paths[0]), agent_api._LEGACY_REFRESH_MARKER)
    if os.path.exists(marker):
        os.unlink(marker)
    before = time.time() - 1
    with agent_api._lock_target(name, "test target lock"):
        for path in paths:
            assert os.stat(path).st_mtime >= before, path


@pytest.mark.parametrize("held", [0, 1], ids=["account-root", "legacy-root"])
def test_a_target_lock_waits_for_a_holder_of_either_root(held: int) -> None:
    # A holder of the legacy file is an earlier edition; a holder of the account file is a
    # current one. A new sender must wait for both.
    import fcntl

    name = "either-root-holder"
    path = agent_api._target_lock_paths(name)[held]
    holder = agent_api._open_private_lock(path, "held test lock")
    fcntl.flock(holder, fcntl.LOCK_EX)
    acquired = threading.Event()

    def contend() -> None:
        with agent_api._lock_target(name, "contended test lock"):
            acquired.set()

    contender = threading.Thread(target=contend, daemon=True)
    try:
        contender.start()
        assert not acquired.wait(0.2), "a held root did not block the sender"
    finally:
        os.close(holder)
    contender.join(5)
    assert acquired.is_set() and not contender.is_alive()


def test_working_confirmation_failure_never_resubmits_and_marks_ambiguous(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle"])

    def fail(*_args: object) -> None:
        raise HerdrUnavailable("no working transition")

    fake.wait_agent_status = fail  # type: ignore[assignment]
    with pytest.raises(AgentDeliveryError, match="retained"):
        send(client(fake), target(), str(tmp_path), "preserve me", max_attempts=2)
    failed = list((tmp_path / "failed").glob("*.json"))  # type: ignore[operator]
    assert len(failed) == 1
    document = json.loads(failed[0].read_text())
    assert document["text"] == "preserve me"
    assert document["delivery_attempts"] == 1
    assert document["possibly_submitted"] is True
    assert len(fake.runs) == 1


def test_send_inspects_terminal_artifact_when_another_drain_consumed_its_id(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    original_enqueue = agent_api._enqueue

    def consumed_enqueue(
        root: str,
        text: str,
        *,
        message_id: str | None,
        serialize: bool,
        max_artifact_bytes: int | None = None,
        deadline_end: float | None = None,
        **_stamps: object,
    ) -> str:
        del message_id, serialize
        identifier = original_enqueue(
            root, text, message_id="cross-drained", serialize=True,
            send_kind="ordinary",
            max_artifact_bytes=max_artifact_bytes, deadline_end=deadline_end,
        )
        source = tmp_path / "inbox/cross-drained.json"
        document = json.loads(source.read_text())
        document["delivery_error"] = "other drain lost confirmation"
        destination = tmp_path / "failed/cross-drained.json"
        source.replace(destination)
        destination.write_text(json.dumps(document), encoding="utf-8")
        return identifier

    monkeypatch.setattr(agent_api, "_enqueue", consumed_enqueue)
    monkeypatch.setattr(
        agent_api,
        "drain",
        lambda *_args, **_kwargs: QueueResult("", (), (), (), None, "delivered"),
    )

    with pytest.raises(AgentPossiblySubmitted, match="other drain lost confirmation"):
        agent_api.send(client(FakeAgentHerdr()), target(), str(tmp_path), "raced")


@pytest.mark.parametrize(
    "change,expected",
    [
        ({"session_value": "wrong"}, "found 0"),
        ({"expected_workspace": "wrong"}, "workspace"),
        ({"expected_cwd": "/wrong"}, "cwd"),
        ({"expected_agent": "claude"}, "agent"),
    ],
)
def test_wrong_identity_workspace_or_cwd_refuses(
    tmp_path: object, change: dict[str, str], expected: str
) -> None:
    fake = FakeAgentHerdr(["idle"])
    with pytest.raises(AgentDeliveryError, match=expected):
        send(client(fake), target(**change), str(tmp_path), "never submit", max_attempts=1)
    assert fake.runs == []
    assert len(list((tmp_path / "inbox").glob("*.json"))) == 1  # type: ignore[operator]
    assert len(list((tmp_path / "failed").glob("*.json"))) == 0  # type: ignore[operator]


def test_session_resolution_cannot_silently_override_asserted_pane(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle"])
    with pytest.raises(AgentDeliveryError, match="expected exact pane"):
        send(client(fake), target(pane_id="w9:p9"), str(tmp_path), "never retarget")
    assert fake.runs == []


@pytest.mark.parametrize("lane", ["inbox.v2", "cancel", "not_after"])
def test_queues_using_rust_only_lanes_are_refused_before_anything_is_typed(
    tmp_path: Path, lane: str,
) -> None:
    root = tmp_path / "queue"
    enqueue(str(root), "an ordinary prompt", message_id="first")
    if lane == "not_after":
        item = root / "inbox" / "first.json"
        document = json.loads(item.read_text(encoding="utf-8"))
        document["not_after"] = 4_102_444_800_000  # future: passed ones drain expired
        item.write_text(json.dumps(document), encoding="utf-8")
    else:
        (root / lane).mkdir(mode=0o700)
        (root / lane / "waiting.json").write_text('{"id": "waiting", "text": "t"}', encoding="utf-8")
    fake = FakeAgentHerdr(["idle"])
    for operation in (
        lambda: drain(client(fake), target(), str(root)),
        lambda: send(client(fake), target(), str(root), "another prompt"),
        lambda: enqueue(str(root), "another prompt"),
    ):
        with pytest.raises(AgentDeliveryError, match="only the Rust edition of agentctl honours"):
            operation()
    assert fake.runs == []
    assert sorted(path.name for path in (root / "inbox").iterdir()) == ["first.json"]


@pytest.mark.parametrize("lane", ["inbox.v2", "inbox"])
def test_a_proved_raw_slash_command_is_never_typed_by_this_edition(
    tmp_path: Path, lane: str,
) -> None:
    # #2838: the Rust edition queues a proved bare slash command in
    # inbox.v2/ with its raw_slash provenance. This edition refuses to drain,
    # deliver or enqueue beside it (and beside one found in inbox/), typing
    # nothing.
    root = tmp_path / "queue"
    enqueue(str(root), "an ordinary prompt", message_id="first")
    # Only the key is read here; the provenance under it is the Rust edition's.
    document = {"id": "raw-1", "text": "/compact", "raw_slash": {"sender": "lead"}}
    if lane == "inbox":
        (root / "inbox" / "raw-1.json").write_text(json.dumps(document), encoding="utf-8")
    else:
        (root / lane).mkdir(mode=0o700)
        (root / lane / "raw-1.json").write_text(json.dumps(document), encoding="utf-8")
    fake = FakeAgentHerdr(["idle"])
    for operation in (
        lambda: drain(client(fake), target(), str(root)),
        lambda: send(client(fake), target(), str(root), "another prompt"),
        lambda: enqueue(str(root), "another prompt"),
    ):
        with pytest.raises(AgentDeliveryError, match="proved bare slash"):
            operation()
    assert fake.runs == []
    assert json.loads((root / lane / "raw-1.json").read_text(encoding="utf-8")) == document


def test_a_typed_raw_slash_filing_is_never_rechecked_requeued_or_reclassified(
    tmp_path: Path,
) -> None:
    # #2838: a typed, misrouted Rust filing whose echo this edition might
    # read as arrival (or whose absence it might read as non-arrival) stands
    # byte for byte: no proof, no requeue stripping its stamps for a later
    # Rust drain, no reclassification, and a same-id send refuses honestly.
    root = tmp_path / "queue"
    enqueue(str(root), "an ordinary prompt", message_id="first")
    document = {
        "id": "raw-1", "text": "/compact", "raw": True,
        "raw_slash": {"sender": "lead", "proof": "manager", "sender_token": "g"},
        "typing_began": True, "possibly_submitted": True,
        "probable_misroute": True, "reached_target": "proven_not",
        "delivery_error": "it reached another program",
    }
    failed = root / "failed"
    failed.mkdir(mode=0o700, exist_ok=True)
    (failed / "raw-1.json").write_text(json.dumps(document), encoding="utf-8")
    before = (failed / "raw-1.json").read_bytes()
    fake = FakeAgentHerdr(["idle"])
    fake.read_text = "❯ /compact\n"
    info = fake.pane_info("w1:p1")
    proof, verdict, _evidence = agent_api.arrival_recheck(client(fake), info, document)
    assert proof is None and verdict == agent_api.REACHED_UNPROVEN
    assert agent_api.reclassify_unproven(client(fake), info, str(root)) == []
    assert not agent_api.reclassify_failed_delivered(str(root), "raw-1", str(failed / "raw-1.json"), "echo", "w1:p1")
    with pytest.raises(AgentDeliveryError, match="only the Rust edition"):
        agent_api.requeue_failed_id(str(root), "raw-1", str(failed / "raw-1.json"))
    with pytest.raises(AgentPossiblySubmitted, match="only the Rust edition"):
        send(client(fake), target(), str(root), "again", message_id="raw-1")
    assert fake.runs == []
    assert (failed / "raw-1.json").read_bytes() == before
    assert not (root / "inbox.v2" / "raw-1.json").exists()
    assert not (root / "processed" / "raw-1.json").exists()


def test_prompts_set_aside_by_the_rust_edition_neither_block_nor_return(tmp_path: Path) -> None:
    root = tmp_path / "queue"
    enqueue(str(root), "an ordinary prompt", message_id="first")
    (root / "cancelled").mkdir(mode=0o700)
    (root / "cancelled" / "gone.json").write_text('{"id": "gone", "text": "t"}', encoding="utf-8")
    (root / "cancel").mkdir(mode=0o700)
    with pytest.raises(AgentDeliveryError, match="message id already exists"):
        enqueue(str(root), "re-queued after it was set aside", message_id="gone")
    fake = FakeAgentHerdr(["idle"])
    drain(client(fake), target(), str(root))
    assert fake.runs == ["an ordinary prompt"]


def _write_tombstone(root: Path, identifier: str) -> None:
    (root / "cancel").mkdir(mode=0o700, exist_ok=True)
    (root / "cancel" / f"{identifier}.json").write_text(
        json.dumps({"id": identifier, "reason": "lifted", "cancelled_at": 1.0}),
        encoding="utf-8")


def _write_queue_doc(root: Path, lane: str, identifier: str, **fields: object) -> None:
    (root / lane).mkdir(mode=0o700, parents=True, exist_ok=True)
    (root / lane / f"{identifier}.json").write_text(
        json.dumps({"id": identifier, "text": f"the {identifier} prompt",
                    "queued_at": 1.0, **fields}), encoding="utf-8")


def test_a_spent_tombstone_neither_blocks_nor_survives_a_drain(tmp_path: Path) -> None:
    # An older revive copied tombstones beside the cancelled and
    # failed copies it had just made, and no drain had an item left
    # to clear them with: this edition refused such a queue for
    # good. A tombstone whose only copies are settled has no work
    # left, so an enqueue doesn't wait for a drain to remove it,
    # and the drain that does run removes it under the lock.
    root = tmp_path / "queue"
    enqueue(str(root), "an ordinary prompt", message_id="first")
    _write_queue_doc(root, "cancelled", "gone", delivery_state="cancelled",
                     cancel_reason="cancelled", cancelled_at=1.0)
    _write_queue_doc(root, "failed", "failed-1", delivery_attempts=3,
                     delivery_error="it didn't land")
    _write_queue_doc(root, "processed", "done-1")
    _write_queue_doc(root, "failed-archive-2026-12-16", "old-1",
                     delivery_attempts=3, delivery_error="it didn't land")
    for identifier in ("gone", "failed-1", "done-1", "old-1"):
        _write_tombstone(root, identifier)
    enqueue(str(root), "later work", message_id="later")
    assert sorted(p.name for p in (root / "cancel").glob("*.json")) == [
        "done-1.json", "failed-1.json", "gone.json", "old-1.json"]
    fake = FakeAgentHerdr(["idle"])
    drain(client(fake), target(), str(root))
    assert fake.runs == ["an ordinary prompt", "later work"]
    assert not list((root / "cancel").glob("*.json"))


@pytest.mark.parametrize("shape", [
    "pending", "inflight", "failed-barrier", "acked-barrier",
    "barrier-beside-cancelled", "unknown"])
def test_a_tombstone_that_still_has_work_keeps_refusing(
    tmp_path: Path, shape: str,
) -> None:
    # The other half of the predicate. A live copy is what the
    # tombstone stops, a failed barrier's tombstone is the
    # operator's only release record until a Rust drain settles it
    # (a cancelled copy beside the filing doesn't change that), and
    # an unknown id's sets a later arrival aside too.
    root = tmp_path / "queue"
    enqueue(str(root), "an ordinary prompt", message_id="first")
    barrier = {"kind": "barrier", "sequence": 0}
    if shape == "pending":
        enqueue(str(root), "hold the release", message_id="hold-1")
    elif shape == "inflight":
        enqueue(str(root), "maybe typed", message_id="hold-1")
        os.replace(root / "inbox/hold-1.json", root / "inflight/hold-1.json")
    elif shape in ("failed-barrier", "barrier-beside-cancelled"):
        _write_queue_doc(root, "failed", "hold-1", delivery_attempts=3,
                         delivery_error="the paste may have been submitted",
                         delivery_order=barrier)
        if shape == "barrier-beside-cancelled":
            _write_queue_doc(root, "cancelled", "hold-1",
                             delivery_state="cancelled",
                             cancel_reason="cancelled", cancelled_at=1.0)
    elif shape == "acked-barrier":
        _write_queue_doc(root, "failed-archive-2026-12-16", "hold-1",
                         delivery_attempts=3,
                         delivery_error="the paste may have been submitted",
                         delivery_order=barrier)
    _write_tombstone(root, "hold-1")
    fake = FakeAgentHerdr(["idle"])
    for operation in (
        lambda: drain(client(fake), target(), str(root)),
        lambda: enqueue(str(root), "another prompt"),
    ):
        with pytest.raises(AgentDeliveryError, match="only the Rust edition of agentctl honours"):
            operation()
    assert fake.runs == []
    assert (root / "cancel/hold-1.json").exists()


def test_expiry_leaves_a_tombstoned_prompt_for_the_claim(tmp_path: Path) -> None:
    # Expiry used to set a tombstoned prompt aside expired, which
    # relabelled an operator's cancel and, beside a live claim, work
    # that may already be typed. It judges every copy now and skips
    # a retirement for the claim to name. Setting the pending copy
    # aside still consumes only a spent tombstone, though: a live
    # duplicate in another lane is exactly what one still stops.
    import time

    root = tmp_path / "queue"
    enqueue(str(root), "ancient work", message_id="old-1")
    enqueue(str(root), "duplicated work", message_id="dup-1")
    for identifier in ("old-1", "dup-1"):
        path = root / "inbox" / f"{identifier}.json"
        document = json.loads(path.read_text(encoding="utf-8"))
        document["queued_at"] = time.time() - 3600
        path.write_text(json.dumps(document), encoding="utf-8")
        _write_tombstone(root, identifier)
    _write_queue_doc(root, "inflight", "dup-1", text="duplicated work")
    assert agent_api.expire_pending(str(root), 60.0, time.time()) == []
    assert (root / "inbox/old-1.json").exists()
    assert (root / "inbox/dup-1.json").exists()
    for identifier in ("old-1", "dup-1"):
        path = root / "inbox" / f"{identifier}.json"
        document = json.loads(path.read_text(encoding="utf-8"))
        aside = agent_api._set_aside_reason(
            str(root), path.name, document, agent_api._now_millis())
        assert aside == ("cancelled", "lifted")
        agent_api._set_aside(str(root), str(path), document, aside[0], aside[1])
    assert not (root / "cancel/old-1.json").exists()
    assert (root / "cancel/dup-1.json").exists()


@pytest.mark.parametrize("identifier", ["../escape", "/absolute", ".hidden", "bad/name", ""])
def test_enqueue_rejects_unsafe_message_ids(tmp_path: object, identifier: str) -> None:
    with pytest.raises(AgentDeliveryError, match="message id"):
        enqueue(str(tmp_path), "safe text", message_id=identifier)


def test_concurrent_explicit_message_id_is_created_exactly_once(tmp_path: Path) -> None:
    barrier = threading.Barrier(2)
    successes: list[str] = []
    failures: list[BaseException] = []

    def create() -> None:
        barrier.wait()
        try:
            successes.append(enqueue(str(tmp_path), "one durable value", message_id="same-id"))
        except BaseException as exc:
            failures.append(exc)

    threads = [threading.Thread(target=create) for _ in range(2)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(5)

    assert successes == ["same-id"]
    assert len(failures) == 1
    assert isinstance(failures[0], AgentDeliveryError)
    assert json.loads((tmp_path / "inbox/same-id.json").read_text())["text"] == "one durable value"


@pytest.mark.parametrize("missing", [Target(), Target(pane_id="")])
def test_missing_target_is_rejected_before_queue_mutation(
    tmp_path: Path, missing: Target
) -> None:
    root = tmp_path / "queue"
    with pytest.raises(AgentDeliveryError, match="target needs"):
        send(client(FakeAgentHerdr()), missing, str(root), "do not strand me")
    assert not root.exists()


@pytest.mark.parametrize(
    "payload",
    [
        '{"id":"bad","text":NaN}\n',
        '{"id":"bad","text":"prompt","delivery_attempts":true}\n',
        '{"id":"bad","text":""}\n',
    ],
)
def test_nonstandard_or_unsafe_queue_documents_are_quarantined(
    tmp_path: Path, payload: str
) -> None:
    inbox = tmp_path / "inbox"
    inbox.mkdir(parents=True, mode=0o700)
    (inbox / "bad.json").write_text(payload, encoding="utf-8")

    result = drain(client(FakeAgentHerdr()), target(), str(tmp_path))

    assert result.quarantined == ("bad",)
    assert list((tmp_path / "failed").glob("bad.json"))


def test_exhausted_fifo_head_is_pending_not_success(tmp_path: Path) -> None:
    inbox = tmp_path / "inbox"
    inbox.mkdir(parents=True, mode=0o700)
    (inbox / "exhausted.json").write_text(
        '{"id":"exhausted","text":"keep me","delivery_attempts":1}\n',
        encoding="utf-8",
    )

    result = drain(
        client(FakeAgentHerdr()), target(), str(tmp_path), max_attempts=1
    )

    assert result.outcome == "pending"
    assert result.pending == ("exhausted",)
    assert result.blocked is not None and "maximum delivery-attempt" in result.blocked


def test_fifo_queue_artifact_is_quarantined_without_blocking(tmp_path: Path) -> None:
    inbox = tmp_path / "inbox"
    inbox.mkdir(parents=True, mode=0o700)
    os.mkfifo(inbox / "pipe.json", mode=0o600)

    result = drain(client(FakeAgentHerdr()), target(), str(tmp_path))

    assert result.quarantined == ("pipe",)
    assert stat.S_ISFIFO((tmp_path / "failed/pipe.json").lstat().st_mode)


def test_queue_directories_are_tightened_and_symlink_lock_is_refused(tmp_path: Path) -> None:
    inbox = tmp_path / "inbox"
    inbox.mkdir(mode=0o755)
    enqueue(str(tmp_path), "queued")
    assert stat.S_IMODE(inbox.stat().st_mode) == 0o700

    victim = tmp_path / "victim"
    victim.write_text("do not touch", encoding="utf-8")
    (tmp_path / ".delivery.lock").unlink()
    (tmp_path / ".delivery.lock").symlink_to(victim)
    with pytest.raises(AgentDeliveryError, match="cannot open queue delivery lock"):
        drain(client(FakeAgentHerdr(["idle"])), target(), str(tmp_path))
    assert victim.read_text(encoding="utf-8") == "do not touch"


@pytest.mark.parametrize("operation", ["enqueue", "drain", "drain-binding"])
@pytest.mark.parametrize("replacement", ["directory", "directory-reused-lock", "lock"])
def test_queue_waiter_refuses_archived_directory_or_replaced_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, operation: str, replacement: str,
) -> None:
    active = tmp_path / "worker"
    queue = active / "queue"
    archive = tmp_path / "archive" / "worker-old"
    archive.parent.mkdir(mode=0o700)
    enqueue(str(queue), "old pending prompt", message_id="old")
    agent_api._bind_queue(str(queue), target())
    (active / "agent.json").write_text("old lifetime\n", encoding="utf-8")
    for folder in ("inflight", "failed", "processed"):
        agent_api._atomic_json(str(queue / folder / "retained.json"), {"text": folder})

    def artifacts(root: Path) -> dict[str, bytes]:
        return {str(path.relative_to(root)): path.read_bytes()
                for path in root.rglob("*") if path.is_file()}

    lock_name = ".binding.lock" if operation == "drain-binding" else ".delivery.lock"
    holder = agent_api._open_private_lock(str(queue / lock_name), "test queue holder")
    original_flock = fcntl.flock
    original_flock(holder, fcntl.LOCK_EX)
    held = os.fstat(holder)
    attempted = False
    expected: dict[Path, dict[str, bytes]] = {}

    def replace_while_waiting(descriptor: int, mode: int) -> None:
        nonlocal attempted
        observed = os.fstat(descriptor)
        if (not attempted and mode == fcntl.LOCK_EX
                and (observed.st_dev, observed.st_ino) == (held.st_dev, held.st_ino)):
            attempted = True
            with pytest.raises(BlockingIOError):
                original_flock(descriptor, mode | fcntl.LOCK_NB)
            if replacement == "lock":
                path = queue / lock_name
                path.rename(path.with_name(f".retired{lock_name}"))
                os.close(agent_api._open_private_lock(str(path), "replacement queue lock"))
                expected[active] = artifacts(active)
            else:
                active.rename(archive)
                enqueue(str(queue), "new lifetime prompt", message_id="new")
                agent_api._bind_queue(str(queue), target(session_value="session-2"))
                (active / "agent.json").write_text("new lifetime\n", encoding="utf-8")
                if replacement == "directory-reused-lock":
                    path = queue / lock_name
                    path.rename(path.with_name(f".replacement{lock_name}"))
                    # Directory identity is independent of the exact lock inode.
                    os.link(archive / "queue" / lock_name, path)
                expected[archive] = artifacts(archive)
                expected[active] = artifacts(active)
            original_flock(holder, fcntl.LOCK_UN)
        original_flock(descriptor, mode)

    monkeypatch.setattr(fcntl, "flock", replace_while_waiting)
    fake = FakeAgentHerdr(["idle", "working", "idle"])
    try:
        with pytest.raises(AgentDeliveryError, match="changed while waiting") as error:
            if operation == "enqueue":
                enqueue(str(queue), "stale writer prompt", message_id="stale")
            else:
                drain(client(fake), target(), str(queue))
    finally:
        os.close(holder)
    assert attempted, "the operation must actually contend on the old lock"
    assert type(error.value) is AgentDeliveryError
    assert fake.runs == []
    assert expected
    for root, snapshot in expected.items():
        assert artifacts(root) == snapshot


def test_drain_keeps_queue_generation_from_binding_until_delivery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue = tmp_path / "queue"
    archive = tmp_path / "old-queue"
    enqueue(str(queue), "old pending prompt", message_id="old")
    original_bind = agent_api._bind_queue

    def bind_then_replace(
        root: str, bound_target: Target, *, max_artifact_bytes: int | None = None,
        allow_legacy_workspace_binding: bool = False,
    ) -> tuple[int, int]:
        identity = original_bind(
            root, bound_target, max_artifact_bytes=max_artifact_bytes,
            allow_legacy_workspace_binding=allow_legacy_workspace_binding,
        )
        queue.rename(archive)
        enqueue(str(queue), "new pending prompt", message_id="new")
        original_bind(str(queue), target(session_value="session-2"))
        return identity

    monkeypatch.setattr(agent_api, "_bind_queue", bind_then_replace)
    fake = FakeAgentHerdr(["idle", "working", "idle"])
    with pytest.raises(AgentDeliveryError, match="queue directory changed while waiting"):
        drain(client(fake), target(), str(queue))
    assert fake.runs == []
    assert json.loads((archive / "inbox/old.json").read_text())["delivery_attempts"] == 0
    assert json.loads((queue / "inbox/new.json").read_text())["delivery_attempts"] == 0
    assert list((queue / "failed").iterdir()) == []
    assert list((queue / "processed").iterdir()) == []


def test_timeout_retains_prompt_and_loud_error(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["working"])
    with pytest.raises(AgentDeliveryError, match="remains pending"):
        send(client(fake), target(), str(tmp_path), "poll artifact survives", ready_timeout=0, max_attempts=1)
    pending = next((tmp_path / "inbox").glob("*.json"))  # type: ignore[operator]
    document = json.loads(pending.read_text())
    assert document["text"] == "poll artifact survives"
    assert document["delivery_attempts"] == 0
    assert list((tmp_path / "failed").glob("*.json")) == []  # type: ignore[operator]


def test_fast_idle_working_idle_transition_is_confirmed_without_screen_matching(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle", "idle"])

    def fast_transition(pane_id: str, state: str, timeout_ms: int) -> None:
        assert (pane_id, state, timeout_ms) == ("w1:p1", "working", 30000)
        # Native wait observed working even though a later point probe is already idle.
        fake.states = ["idle"]

    fake.wait_agent_status = fast_transition  # type: ignore[method-assign]
    result = send(client(fake), target(), str(tmp_path), "fast turn")
    assert result.delivered == (result.message_id,)
    assert fake.runs == ["fast turn"]
    assert status(client(fake), target(), str(tmp_path))["agent_status"] == "idle"


def test_post_run_transport_crash_is_quarantined_once_as_possibly_submitted(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle"])

    def crash_after_possible_accept(_pane_id: str, text: str) -> None:
        fake.runs.append(text)
        raise RuntimeError("connection vanished after write")

    fake.prompt_agent = crash_after_possible_accept  # type: ignore[assignment]
    with pytest.raises(AgentDeliveryError, match="may have been submitted"):
        send(client(fake), target(), str(tmp_path), "only once", max_attempts=3)
    assert fake.runs == ["only once"]
    document = json.loads(next((tmp_path / "failed").glob("*.json")).read_text())  # type: ignore[operator]
    assert document["possibly_submitted"] is True
    assert document["delivery_attempts"] == 1


def test_queue_binding_refuses_a_different_session_without_moving_prompt(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["working"])
    with pytest.raises(AgentDeliveryError, match="remains pending"):
        send(client(fake), target(), str(tmp_path), "bound prompt", ready_timeout=0)
    with pytest.raises(AgentDeliveryError, match="bound to"):
        drain(client(fake), target(session_value="different"), str(tmp_path))
    pending = next((tmp_path / "inbox").glob("*.json"))  # type: ignore[operator]
    assert "bound prompt" in pending.read_text()


def test_status_and_read_cover_arbitrary_target(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle"])
    queued = enqueue(str(tmp_path), "queued")
    snapshot = status(client(fake), target(), str(tmp_path))
    assert snapshot["pending"] == [queued]
    assert snapshot["session_value"] == "session-1"
    assert read(client(fake), target(), lines=17) == "agent transcript\n"


def test_status_on_absent_queue_creates_no_files(tmp_path: Path) -> None:
    root = tmp_path / "does-not-exist"
    fake = FakeAgentHerdr(["idle"])
    snapshot = status(client(fake), target(), str(root))
    assert snapshot["pending"] == []
    assert snapshot["inflight"] == []
    assert snapshot["failed"] == []
    assert not root.exists()


def test_status_refuses_symlinked_queue_or_binding_without_touching_target(tmp_path: Path) -> None:
    real = tmp_path / "real"
    real.mkdir(mode=0o700)
    alias = tmp_path / "alias"
    alias.symlink_to(real, target_is_directory=True)
    fake = FakeAgentHerdr(["idle"])
    with pytest.raises(AgentDeliveryError, match="unsafe queue directory"):
        status(client(fake), target(), str(alias))

    binding = real / "target.json"
    victim = tmp_path / "victim.json"
    victim.write_text("{}", encoding="utf-8")
    binding.symlink_to(victim)
    with pytest.raises(AgentDeliveryError, match="cannot read queue target binding"):
        status(client(fake), target(), str(real))
    assert victim.read_text(encoding="utf-8") == "{}"


def test_status_validates_processed_directory_too(tmp_path: Path) -> None:
    enqueue(str(tmp_path), "queued")
    processed = tmp_path / "processed"
    processed.chmod(0o755)

    with pytest.raises(AgentDeliveryError, match="queue state directory is not private"):
        status(client(FakeAgentHerdr()), target(), str(tmp_path))

    assert stat.S_IMODE(processed.stat().st_mode) == 0o755


def test_status_read_only_validates_existing_binding(tmp_path: Path) -> None:
    fake = FakeAgentHerdr(["working"])
    with pytest.raises(AgentPending):
        send(client(fake), target(), str(tmp_path), "bound", ready_timeout=0)
    before = sorted(str(path.relative_to(tmp_path)) for path in tmp_path.rglob("*"))
    with pytest.raises(AgentDeliveryError, match="bound to"):
        status(client(fake), target(session_value="different"), str(tmp_path))
    after = sorted(str(path.relative_to(tmp_path)) for path in tmp_path.rglob("*"))
    assert after == before


def test_read_falls_back_when_unwrapped_source_is_empty(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle"])
    sources: list[str] = []

    def source_read(_pane_id: str, *, source: str, lines: int) -> str:
        assert lines == 17
        sources.append(source)
        return "" if source == "recent-unwrapped" else "fallback transcript\n"

    fake.read = source_read  # type: ignore[assignment]
    assert read(client(fake), target(), lines=17) == "fallback transcript\n"
    assert sources == ["recent-unwrapped", "recent"]


def test_drain_accepts_existing_subagent_message_shape(tmp_path: object) -> None:
    inbox = tmp_path / "inbox"  # type: ignore[operator]
    inbox.mkdir()
    path = inbox / "000000000007.json"
    path.write_text(json.dumps({"seq": 7, "text": "legacy fifo", "tui_delivery_attempts": 0}))
    fake = FakeAgentHerdr(["idle"])
    result = drain(client(fake), target(), str(tmp_path))
    assert result.delivered == ("000000000007",)
    assert fake.runs == ["legacy fifo"]
    assert os.path.isfile(tmp_path / "processed" / path.name)  # type: ignore[operator]


def _queue_at(inbox: Path, name: str, queued_at: object, text: str) -> None:
    """Write one inbox entry as ``enqueue`` would, with the given ``queued_at``."""
    entry = {"id": name, "text": text, "queued_at": queued_at, "delivery_attempts": 0}
    (inbox / f"{name}.json").write_text(json.dumps(entry) + "\n")


def test_drain_types_the_inbox_in_queue_order_not_file_name_order(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A chat request's file is named for its key, a hash, so names sort in no useful order.
    # Here they sort opposite to the queue times, two entries share a time, and the directory
    # lists them in reverse name order, so only the sort key can put them right.
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    _queue_at(inbox, "chat-d", 100.5, "first")
    _queue_at(inbox, "chat-c", 200, "second")
    _queue_at(inbox, "chat-a", 300, "third")
    _queue_at(inbox, "chat-b", 300.0, "fourth")
    listdir = os.listdir
    monkeypatch.setattr(os, "listdir", lambda path=".": sorted(listdir(path), reverse=True))
    fake = FakeAgentHerdr(["idle"])
    result = drain(client(fake), target(), str(tmp_path))
    assert fake.runs == ["first", "second", "third", "fourth"]
    assert result.delivered == ("chat-d", "chat-c", "chat-a", "chat-b")
    assert result.pending == ()


def test_a_held_oldest_prompt_holds_newer_prompts_whose_names_sort_first(tmp_path: Path) -> None:
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    _queue_at(inbox, "chat-zzz", 100, "oldest")
    _queue_at(inbox, "chat-aaa", 200, "middle")
    _queue_at(inbox, "chat-mmm", 300, "newest")
    busy = FakeAgentHerdr(["working"])
    held = drain(client(busy), target(), str(tmp_path), ready_timeout=0)
    assert held.outcome == "pending"
    assert held.delivered == ()
    assert busy.runs == []
    oldest = json.loads((inbox / "chat-zzz.json").read_text())
    assert oldest["delivery_state"] == "pending"
    assert oldest["delivery_error"]
    for name in ("chat-aaa", "chat-mmm"):
        assert "delivery_state" not in json.loads((inbox / f"{name}.json").read_text()), name

    idle = FakeAgentHerdr(["idle"])
    result = drain(client(idle), target(), str(tmp_path))
    assert idle.runs == ["oldest", "middle", "newest"]
    assert result.delivered == ("chat-zzz", "chat-aaa", "chat-mmm")


@pytest.mark.parametrize(
    "queued_at",
    [None, '"2026-10-03T10:00:00Z"', "true", "null", "1e400", "1" + "0" * 400],
    ids=["absent", "text", "bool", "null", "overflowing-float", "overflowing-int"],
)
def test_drain_puts_an_entry_without_a_finite_numeric_queue_time_first(
    tmp_path: Path, queued_at: str | None,
) -> None:
    # The subagent message shape numbers its file names in sequence and records `queued_at` as
    # text, if at all, so it cannot be placed by time; nor can a `queued_at` that is true, null,
    # or too large for a finite float. The timed entry is queued at time 0, so an untimed entry
    # taken as queued at time 0 would follow it by name.
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    _queue_at(inbox, "chat-a", 0, "timed")
    field = "" if queued_at is None else f', "queued_at": {queued_at}'
    (inbox / "chat-z.json").write_text('{"text": "untimed"' + field + "}\n")
    fake = FakeAgentHerdr(["idle"])
    drain(client(fake), target(), str(tmp_path))
    assert fake.runs == ["untimed", "timed"]


def test_drain_takes_entries_without_a_queue_time_by_file_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The directory lists the entries in reverse name order, so only the sort key can put
    # the two untimed entries ahead of the timed one in name order.
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    _queue_at(inbox, "chat-a", 0, "timed")
    (inbox / "chat-y.json").write_text('{"text": "untimed y"}\n')
    (inbox / "chat-z.json").write_text('{"text": "untimed z", "queued_at": "10:00"}\n')
    listdir = os.listdir
    monkeypatch.setattr(os, "listdir", lambda path=".": sorted(listdir(path), reverse=True))
    fake = FakeAgentHerdr(["idle"])
    drain(client(fake), target(), str(tmp_path))
    assert fake.runs == ["untimed y", "untimed z", "timed"]


def test_bounded_drain_types_nothing_before_an_oversized_entry(tmp_path: Path) -> None:
    # The drain cannot read an oversized entry's queue time, so it cannot tell which prompts
    # were queued before it. It refuses the entry, as before, before it types any prompt, even
    # one queued earlier: chat-z records a later time than chat-a, which is queued at time 0.
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    _queue_at(inbox, "chat-a", 0, "timed")
    _queue_at(inbox, "chat-z", 2.0, "x" * 1000)
    fake = FakeAgentHerdr()
    with pytest.raises(AgentDeliveryError, match="exceeds max_artifact_bytes"):
        drain(client(fake), target(), str(tmp_path), max_artifact_bytes=1000)
    assert fake.runs == []
    assert sorted(path.name for path in inbox.iterdir()) == ["chat-a.json", "chat-z.json"]


def test_drain_cli_returns_temporary_failure_when_fifo_remains_blocked(
    tmp_path: object, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        agent_cli,
        "drain",
        lambda *_args, **_kwargs: QueueResult("", (), (), ("pending",), "agent still working"),
    )
    assert agent_cli.main(["drain", "--pane", "w1:p1", "--queue", str(tmp_path)]) == 75


@pytest.mark.parametrize(
    "raw",
    [b"{not json\n", b'{"id":"bad","text":7}\n', b'{"id":[],"text":"bad"}\n'],
)
def test_invalid_fifo_head_preserves_raw_and_does_not_block_valid(
    tmp_path: object, raw: bytes
) -> None:
    inbox = tmp_path / "inbox"  # type: ignore[operator]
    inbox.mkdir()
    bad = inbox / "000000000001.json"
    bad.write_bytes(raw)
    good = inbox / "000000000002.json"
    good.write_text(json.dumps({"id": "good", "text": "deliver me"}) + "\n")
    fake = FakeAgentHerdr(["idle"])
    result = drain(client(fake), target(), str(tmp_path))
    failed = tmp_path / "failed" / bad.name  # type: ignore[operator]
    assert failed.read_bytes() == raw
    metadata = json.loads((tmp_path / "failed" / f"{bad.name}.error").read_text())  # type: ignore[operator]
    assert metadata["outcome"] == "invalid_message"
    assert result.quarantined == ("000000000001",)
    assert result.delivered == ("good",)
    assert fake.runs == ["deliver me"]


def test_crash_after_run_before_wait_is_never_resubmitted_on_restart(tmp_path: object) -> None:
    fake = FakeAgentHerdr(["idle"])

    def crash_after_run(_pane: str, _state: str, _timeout: int) -> None:
        raise KeyboardInterrupt("simulated process death")

    fake.wait_agent_status = crash_after_run  # type: ignore[assignment]
    with pytest.raises(KeyboardInterrupt):
        send(client(fake), target(), str(tmp_path), "at most once")
    assert fake.runs == ["at most once"]
    assert len(list((tmp_path / "inflight").glob("*.json"))) == 1  # type: ignore[operator]

    restarted = FakeAgentHerdr(["idle"])
    result = drain(client(restarted), target(), str(tmp_path))
    assert restarted.runs == []
    assert len(list((tmp_path / "inflight").glob("*.json"))) == 0  # type: ignore[operator]
    assert len(list((tmp_path / "failed").glob("*.json"))) == 1  # type: ignore[operator]
    assert result.outcome == "possibly_submitted"


def test_crash_after_inflight_rename_before_metadata_or_run_is_never_resubmitted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake = FakeAgentHerdr(["idle"])
    original = agent_api._atomic_json

    def crash_on_inflight(
        path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None,
    ) -> None:
        if Path(path).parent.name == "inflight":
            raise KeyboardInterrupt("simulated death immediately after durable rename")
        original(path, document, max_artifact_bytes=max_artifact_bytes)

    monkeypatch.setattr(agent_api, "_atomic_json", crash_on_inflight)
    with pytest.raises(KeyboardInterrupt):
        send(client(fake), target(), str(tmp_path), "rename barrier")
    assert fake.runs == []
    assert list((tmp_path / "inbox").glob("*.json")) == []
    assert len(list((tmp_path / "inflight").glob("*.json"))) == 1

    monkeypatch.setattr(agent_api, "_atomic_json", original)
    restarted = FakeAgentHerdr(["idle"])
    result = drain(client(restarted), target(), str(tmp_path))
    assert restarted.runs == []
    assert result.outcome == "possibly_submitted"
    assert len(list((tmp_path / "failed").glob("*.json"))) == 1


def test_crash_during_busy_wait_stays_pending_and_delivers_after_restart(tmp_path: Path) -> None:
    busy = FakeAgentHerdr(["working"])

    def crash_while_waiting(_seconds: float) -> None:
        raise KeyboardInterrupt("simulated process death before injection")

    with pytest.raises(KeyboardInterrupt):
        send(
            client(busy),
            target(),
            str(tmp_path),
            "still safe",
            ready_timeout=900,
            sleep=crash_while_waiting,
        )
    assert busy.runs == []
    assert len(list((tmp_path / "inbox").glob("*.json"))) == 1
    assert list((tmp_path / "inflight").glob("*.json")) == []
    assert list((tmp_path / "failed").glob("*.json")) == []

    restarted = FakeAgentHerdr(["idle"])
    result = drain(client(restarted), target(), str(tmp_path))
    assert restarted.runs == ["still safe"]
    assert result.outcome == "delivered"
    assert result.pending == ()


def test_send_failures_have_distinct_typed_machine_outcomes(tmp_path: Path) -> None:
    busy = FakeAgentHerdr(["working"])
    with pytest.raises(AgentPending) as pending:
        send(client(busy), target(), str(tmp_path / "pending"), "safe", ready_timeout=0)
    assert pending.value.outcome == "pending"
    assert os.path.isfile(pending.value.artifact)

    ambiguous = FakeAgentHerdr(["idle"])
    ambiguous.wait_agent_status = lambda *_args: (_ for _ in ()).throw(HerdrUnavailable("lost"))  # type: ignore[method-assign]
    with pytest.raises(AgentPossiblySubmitted) as submitted:
        send(client(ambiguous), target(), str(tmp_path / "ambiguous"), "unsafe")
    assert submitted.value.outcome == "possibly_submitted"
    assert os.path.isfile(submitted.value.artifact)


def test_send_cli_emits_structured_distinct_failure(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    artifact = str(tmp_path / "inbox" / "m.json")
    monkeypatch.setattr(
        agent_cli,
        "send",
        lambda *_a, **_k: (_ for _ in ()).throw(
            AgentPending("busy", message_id="m", artifact=artifact)
        ),
    )
    assert agent_cli.main(["send", "--pane", "w1:p1", "hello"]) == 75
    assert json.loads(capsys.readouterr().out) == {
        "artifact": artifact,
        "error": "busy",
        "message_id": "m",
        "outcome": "pending",
        # #2874: still queued, so a resend under a new id would deliver it twice.
        "safe_to_retry": False,
        "still_queued": True,
        "resend": "do not resend: it is still queued and a later drain types it; follow it "
                  "with the receipt command",
    }

    failed_artifact = str(tmp_path / "failed" / "m2.json")
    monkeypatch.setattr(
        agent_cli,
        "send",
        lambda *_a, **_k: (_ for _ in ()).throw(
            AgentPossiblySubmitted("unknown", message_id="m2", artifact=failed_artifact)
        ),
    )
    assert agent_cli.main(["send", "--pane", "w1:p1", "hello"]) == 76
    possibly = json.loads(capsys.readouterr().out)
    assert possibly["safe_to_retry"] is False and possibly["still_queued"] is False


def test_drain_cli_distinguishes_quarantine_from_pending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        agent_cli,
        "drain",
        lambda *_args, **_kwargs: QueueResult(
            "", (), ("ambiguous",), (), None, "possibly_submitted"
        ),
    )
    assert agent_cli.main(["drain", "--pane", "w1:p1", "--queue", str(tmp_path)]) == 76


def test_primary_drain_exits_in_the_shared_ranking() -> None:
    # #3091's ranking, which this edition read backwards until a failed
    # teaching made it visible (owner 358): both editions filed the
    # barrier and held the same remainder, and only the exit differed.
    # The compatibility commands above keep their older ranking in both
    # editions, so they aren't this test's subject.
    def result(
        delivered: tuple[str, ...] = (), quarantined: tuple[str, ...] = (),
        pending: tuple[str, ...] = (), blocked: str | None = None,
        outcome: str = "delivered", cancelled: tuple[str, ...] = (),
        unknown: tuple[str, ...] = (),
    ) -> QueueResult:
        return QueueResult("", delivered, quarantined, pending, blocked, outcome,
                           cancelled=cancelled, unknown=unknown)

    assert primary_cli._drain_exit(result(delivered=("a",))) == 0
    assert primary_cli._drain_exit(result()) == 0
    assert primary_cli._drain_exit(
        result(pending=("a",), blocked="still waiting", outcome="pending")) == 75
    # A quarantine outranks the remainder it left behind.
    assert primary_cli._drain_exit(result(
        quarantined=("teach-1",), pending=("notice-1", "old-1"),
        blocked="held by delivery order", outcome="pending")) == 76
    assert primary_cli._drain_exit(
        result(quarantined=("a",), outcome="possibly_submitted")) == 76
    # An unknown queue state outranks even that. This edition's own
    # paths never name one, since it runs no wrapper, but the shared
    # ranking still answers for a result that does.
    assert primary_cli._drain_exit(result(
        unknown=("a",), quarantined=("b",), blocked="still waiting")) == 1
    # Setting prompts aside untyped is a real ending here, an expired
    # pending prompt included, and it isn't a success on its own.
    assert primary_cli._drain_exit(result(cancelled=("a",))) == 65
    assert primary_cli._drain_exit(
        result(delivered=("a",), cancelled=("b",))) == 0
    assert primary_cli._drain_exit(result(
        cancelled=("a",), pending=("b",), blocked="still waiting",
        outcome="pending")) == 75


def test_enqueue_and_delivery_state_transitions_fsync(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    calls: list[int] = []
    real_fsync = os.fsync

    def recording_fsync(descriptor: int) -> None:
        calls.append(descriptor)
        real_fsync(descriptor)

    monkeypatch.setattr("agentctl.agent.os.fsync", recording_fsync)
    fake = FakeAgentHerdr(["idle"])
    send(client(fake), target(), str(tmp_path), "durable")
    # Enqueue file+directory, inbox->inflight, inflight update, and
    # inflight->processed each require syncs; keep the assertion structural.
    assert len(calls) >= 8


@pytest.mark.parametrize("ordering", ["between-positionals", "prefix-and-middle", "named-suffix"])
def test_stop_refusal_legacy_prepass_preserves_valid_intermixed_syntax(
    ordering: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    registry = str(tmp_path / "unused-registry")
    binary = "literal-herdr"
    seen: dict[str, object] = {}

    class Backend:
        def stop(self, name: str, **options: object) -> dict[str, object]:
            seen["name"] = name
            seen["options"] = options
            return {"name": name, "stopped": True}

    def client_factory(*, herdr_bin: str) -> HerdrClient:
        seen["binary"] = herdr_bin
        return cast(HerdrClient, object())

    def manager_factory(_client: HerdrClient, selected_registry: str) -> Backend:
        seen["registry"] = selected_registry
        return Backend()

    monkeypatch.setattr(agent_cli, "HerdrClient", client_factory)
    monkeypatch.setattr(agent_cli, "ManagedAgents", manager_factory)
    if ordering == "between-positionals":
        arguments = ["stop", "--registry", registry, "worker", "--herdr-bin", binary]
    elif ordering == "prefix-and-middle":
        arguments = ["--registry", registry, "stop", "--herdr-bin", binary, "worker"]
    else:
        arguments = ["--herdr-bin", binary, "stop", "--registry", registry, "--name", "worker"]
    assert agent_cli.main(arguments) == 0
    captured = capsys.readouterr()
    assert json.loads(captured.out) == {"name": "worker", "stopped": True} and captured.err == ""
    assert seen == {
        "registry": registry, "binary": binary, "name": "worker",
        "options": {"expected_token": None, "recover_legacy_adoption": False,
                    "retire_dead_adoption": False, "retire_dead_native": False,
                    "expected_record_sha256": None, "keep_slot": False},
    }
    assert not (tmp_path / "unused-registry").exists()


@pytest.mark.parametrize("edition", ["primary", "legacy"])
@pytest.mark.parametrize("possibly_submitted", [False, True])
def test_stop_refusal_changes_leave_ordinary_send_pending_json_and_stderr_unchanged(
    edition: str, possibly_submitted: bool, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    error = (AgentPossiblySubmitted("uncertain", message_id="m", artifact="retained.json")
             if possibly_submitted else AgentPending("busy", message_id="m", artifact="retained.json"))

    class Backend:
        def caller_agent(self) -> None:
            return None

        def send_session(self, _name: str, _text: str, **_options: object) -> dict[str, object]:
            raise error

    def fail_send(*_args: object, **_options: object) -> QueueResult:
        raise error

    monkeypatch.setattr(primary_cli, "Sessions", lambda *_args, **_kwargs: Backend())
    monkeypatch.setattr(agent_cli, "send", fail_send)
    run = primary_cli.main if edition == "primary" else agent_cli.main
    arguments = ["send", "worker", "instruction"] if edition == "primary" else ["send", "--pane=p", "instruction"]
    assert run(arguments) == error.exit_code
    captured = capsys.readouterr()
    assert captured.err == ""
    document = json.loads(captured.out)
    # #2874: the pending prompt is still queued, so neither ending is safe to resend.
    assert {key: document[key] for key in ("outcome", "message_id", "artifact", "error",
                                           "safe_to_retry", "still_queued")} == {
        "outcome": error.outcome, "message_id": "m", "artifact": "retained.json",
        "error": str(error), "safe_to_retry": False, "still_queued": not possibly_submitted,
    }
    assert document["resend"].startswith("do not resend")


def test_a_prompt_too_large_to_type_is_refused_and_a_long_one_warned_about() -> None:
    """#705 oversized-prompt: refused over 120 KiB, warned over 16 KiB, in UTF-8 bytes, worded
    as the Rust edition words it."""
    from agentctl import agent as agent_module

    check = agent_module.prompt_size_check
    assert check("short") is None
    assert check("x" * agent_module.LARGE_PROMPT_BYTES) is None
    warning = check("x" * (agent_module.LARGE_PROMPT_BYTES + 1))
    assert warning is not None and warning.startswith("the prompt is 17 KiB;")
    assert "names the file" in warning
    assert check("x" * agent_module.MAX_TYPED_PROMPT_BYTES) is not None
    with pytest.raises(ValueError, match=r"^the prompt is 122881 bytes, over the 122880-byte limit"):
        check("x" * (agent_module.MAX_TYPED_PROMPT_BYTES + 1))
    with pytest.raises(ValueError, match="nothing was queued"):
        check("\u20ac" * 41_000)


def test_drain_releases_the_queue_lock_while_typing(tmp_path: Path) -> None:
    """#1480: typing runs without the queue lock, so a concurrent send never
    waits out a delivery it is not part of. The fake's prompt blocks on an
    event (no wall-clock wait); while it blocks, the delivery lock must be
    free for another holder."""
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = FakeAgentHerdr()
    fake.run_release = threading.Event()
    outcome: list[object] = []

    def run() -> None:
        try:
            outcome.append(drain(client(fake), target(), str(tmp_path)))
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)

    worker = threading.Thread(target=run)
    worker.start()
    try:
        assert fake.run_entered.wait(10)
        descriptor = os.open(tmp_path / ".delivery.lock", os.O_RDWR)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(descriptor)
    finally:
        fake.run_release.set()
        worker.join(10)
    assert not worker.is_alive()
    result = outcome[0]
    assert isinstance(result, QueueResult), repr(result)
    assert result.delivered == ("m1",)
    assert fake.runs == ["hello"]


def test_a_fresh_claim_is_left_for_its_owner_and_a_stale_one_recovers(tmp_path: Path) -> None:
    """#1480 kill-between-claim-and-type: a claimed item whose delivery never
    completed recovers exactly as before (here: quarantined possibly
    submitted), never lost and never typed twice; a live claim is left alone."""
    import time as time_module

    enqueue(str(tmp_path), "claimed", message_id="m1")
    inbox = tmp_path / "inbox"
    inflight = tmp_path / "inflight"
    inflight.mkdir(exist_ok=True)
    source = inbox / "m1.json"
    document = json.loads(source.read_text())
    document.update({
        "possibly_submitted": True, "delivery_state": "inflight",
        "inflight_at": time_module.time(), "delivery_claimed_at": time_module.time(),
        "paste_tracking": True, "inflight_from": "inbox",
    })
    claimed_path = inflight / "m1.json"
    claimed_path.write_text(json.dumps(document))
    source.unlink()
    owner = agent_api._take_claim_lock(str(inflight), "m1.json")
    assert owner is not None
    try:
        assert agent_api._recover_inflight(str(inflight), str(tmp_path / "failed")) == []
        assert claimed_path.exists()
    finally:
        os.close(owner)
    assert agent_api._recover_inflight(str(inflight), str(tmp_path / "failed")) == ["m1"]
    assert (tmp_path / "failed" / "m1.json").exists()


def test_target_lock_root_env_override(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1480: AGENTCTL_TARGET_LOCK_ROOT points target locks at an injected
    root; a relative value is refused (parity with the Rust edition)."""
    root = tmp_path / "locks"
    monkeypatch.setenv("AGENTCTL_TARGET_LOCK_ROOT", str(root))
    assert agent_api._host_target_lock_roots() == (str(root), str(root / "legacy"))
    monkeypatch.setenv("AGENTCTL_TARGET_LOCK_ROOT", "relative/locks")
    with pytest.raises(AgentDeliveryError, match="not an absolute path"):
        agent_api._host_target_lock_roots()
    monkeypatch.delenv("AGENTCTL_TARGET_LOCK_ROOT")
    assert agent_api._env_target_lock_roots() is None


def test_status_reports_the_oldest_pending_age_for_any_item(tmp_path: Path) -> None:
    """#1479: status names the oldest pending item's age, owner or not
    (Rust parity: `oldest_pending_age_seconds`)."""
    drain(client(FakeAgentHerdr()), target(), str(tmp_path))
    enqueue(str(tmp_path), "old note", message_id="old")
    artifact = tmp_path / "inbox/old.json"
    document = json.loads(artifact.read_text())
    document["queued_at"] = 100.0
    artifact.write_text(json.dumps(document))
    result = status(client(FakeAgentHerdr()), target(), str(tmp_path))
    assert result["oldest_pending_queued_at_millis"] == 100_000
    age = result["oldest_pending_age_seconds"]
    assert isinstance(age, int) and age >= 800
