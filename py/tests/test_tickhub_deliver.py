"""The tick-deliver template (#3014), driven with scripted fakes.

No real queue and no real tick: a fake ``agentctl`` answers the receipt
exit code a test names and records every call, and a fake ``tick-hub``
prints the tick a test names. That is the whole contract the shell
template has with either tool.
"""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
from pathlib import Path

import pytest

_TEMPLATE = (
    Path(__file__).resolve().parents[2]
    / "skills/agent-utils-setup/templates/tick-hub/tick-deliver"
)

_AGENTCTL = """#!/bin/sh
printf 'agentctl %s\\n' "$*" >> "$FAKE_LOG"
case "$1" in
  receipt)
    if [ -n "${FAKE_RECEIPT_ERROR:-}" ]; then
      echo "agentctl: no such agent" >&2; exit 1
    fi
    if [ "${FAKE_RECEIPT:-1}" = 1 ]; then
      printf '{"state": "unknown"}\n'
    fi
    if [ "${FAKE_RECEIPT:-1}" = 76 ]; then
      printf '{"state": "failed", "reached_pane": "%s"}\n' "${FAKE_REACHED:-no}"
    fi
    exit "${FAKE_RECEIPT:-1}" ;;
  drain) exit 0 ;;
  send)
    while [ "$#" -gt 0 ]; do
      if [ "$1" = "--file" ]; then cp "$2" "$FAKE_SENT"; fi
      shift
    done
    exit "${FAKE_SEND:-75}"
    ;;
esac
exit 2
"""

_TICK_HUB = """#!/bin/sh
printf 'tick-hub %s\\n' "$*" >> "$FAKE_LOG"
cat "$FAKE_TICK_OUTPUT"
"""

_TICK = """\
HEALTH: gate ok age_secs=60 threshold_secs=3600 detail=""
HEALTH: build stale age_secs=7200 threshold_secs=3600 detail=""
HEALTH: probe missing age_secs=NA threshold_secs=3600 detail=""
NOTE: ops-state: ok (fresh)
[tick-hub: sweep · every 30m]
NOTE: sweep: nothing else
ACTION: sweep now
ACTION: then report
[tick-hub: quiet · every tick]
NOTE: quiet: nothing due
SUPPRESSED: quiet: held by a flag
CLEAN: quiet ran and found nothing to report
[tick-hub: gate · every tick]
ERROR: gate: probe failed
NO_RESULT: gate: no verdict
SKIPPED: gate: a prerequisite is absent
"""


class Harness:
    def __init__(self, root: Path) -> None:
        self.root = root
        (root / "bin").mkdir(parents=True)
        (root / "agent-utils/bin").mkdir(parents=True)
        shutil.copy(_TEMPLATE, root / "bin/tick-deliver")
        for name, text in (("agentctl", _AGENTCTL), ("tick-hub", _TICK_HUB)):
            path = root / "agent-utils/bin" / name
            path.write_text(text)
            path.chmod(path.stat().st_mode | stat.S_IXUSR)
        (root / "bin/tick-deliver").chmod(0o755)
        self.log = root / "calls.txt"
        self.sent = root / "sent.txt"
        self.output = root / "tick-output.txt"
        self.output.write_text(_TICK)

    def run(
        self,
        *args: str,
        receipt: int | None = None,
        receipt_error: bool = False,
        send: int | None = None,
        reached: str | None = None,
    ) -> subprocess.CompletedProcess[str]:
        env = {
            **os.environ,
            "FAKE_LOG": str(self.log),
            "FAKE_SENT": str(self.sent),
            "FAKE_TICK_OUTPUT": str(self.output),
        }
        if receipt is not None:
            env["FAKE_RECEIPT"] = str(receipt)
        if receipt_error:
            env["FAKE_RECEIPT_ERROR"] = "1"
        if send is not None:
            env["FAKE_SEND"] = str(send)
        if reached is not None:
            env["FAKE_REACHED"] = reached
        return subprocess.run(
            [str(self.root / "bin/tick-deliver"), *args],
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )

    def calls(self) -> str:
        return self.log.read_text() if self.log.exists() else ""


@pytest.fixture()
def harness(tmp_path: Path) -> Harness:
    return Harness(tmp_path / "harness")


def test_only_actionable_lines_are_delivered_under_their_headers(harness: Harness) -> None:
    result = harness.run()
    assert result.returncode == 0, result.stderr
    sent = harness.sent.read_text()
    for line in (
        "HEALTH: build stale",
        "HEALTH: probe missing",
        "ACTION: sweep now",
        "ACTION: then report",
        "ERROR: gate: probe failed",
        "NO_RESULT: gate: no verdict",
        "SKIPPED: gate: a prerequisite is absent",
    ):
        assert line in sent
    for absent in ("gate ok", "NOTE:", "SUPPRESSED:", "CLEAN:", "quiet"):
        assert absent not in sent
    assert sent.count("[tick-hub: sweep") == 1
    assert sent.count("[tick-hub: gate") == 1
    calls = harness.calls()
    recorded = (harness.root / ".tick-hub/last-message-id").read_text().strip()
    assert recorded
    assert f"--message-id {recorded}" in calls
    assert "--queue-only" in calls
    assert "--ttl 3600" in calls
    assert "--supersede-key tick-hub:harness:coordinator" in calls


def test_a_pending_message_spends_no_cadence(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    result = harness.run(receipt=75)
    assert result.returncode == 0, result.stderr
    calls = harness.calls()
    assert "agentctl receipt coordinator tick-hub-old" in calls
    assert "tick-hub tick" not in calls
    assert "agentctl send" not in calls
    assert (state / "last-message-id").read_text() == "tick-hub-old\n"


@pytest.mark.parametrize("receipt", [0, 65])
def test_a_terminal_receipt_clears_the_record_and_the_tick_runs(
    harness: Harness, receipt: int
) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    result = harness.run(receipt=receipt)
    assert result.returncode == 0, result.stderr
    assert "tick-hub tick" in harness.calls()
    assert (state / "last-message-id").read_text().strip() != "tick-hub-old"


def test_an_error_alone_delivers_and_a_quiet_tick_sends_nothing(harness: Harness) -> None:
    harness.output.write_text("[tick-hub: gate · every tick]\nERROR: gate: probe failed\n")
    assert harness.run().returncode == 0
    assert "ERROR: gate: probe failed" in harness.sent.read_text()

    quiet = Harness(harness.root.parent / "quiet-harness")
    quiet.output.write_text("HEALTH: gate ok age_secs=60 threshold_secs=3600 detail=\"\"\nNOTE: nothing due\n")
    assert quiet.run().returncode == 0
    assert "agentctl send" not in quiet.calls()
    assert not (quiet.root / ".tick-hub/last-message-id").exists()


def test_each_manager_gets_its_own_config_state_and_recipient(harness: Harness) -> None:
    result = harness.run("manager", "ops-manager.yaml", ".tick-manager")
    assert result.returncode == 0, result.stderr
    calls = harness.calls()
    assert "--config ops-manager.yaml" in calls
    assert "--fired-state .tick-manager/state" in calls
    assert "agentctl send manager" in calls
    assert "--supersede-key tick-hub:harness:manager" in calls
    assert (harness.root / ".tick-manager/last-message-id").exists()


def test_a_receipt_error_is_not_an_unknown_receipt(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    # Unknown and a refused receipt both exit 1; only the unknown JSON
    # proves nothing live waits. An error must spend no cadence.
    result = harness.run(receipt_error=True)
    assert result.returncode != 0
    assert "tick-hub tick" not in harness.calls()
    assert (state / "last-message-id").read_text() == "tick-hub-old\n"


def test_a_queued_tick_is_drained_in_the_same_run(harness: Harness) -> None:
    result = harness.run()
    assert result.returncode == 0, result.stderr
    calls = harness.calls().splitlines()
    send = next(i for i, line in enumerate(calls) if line.startswith("agentctl send"))
    assert any(line.startswith("agentctl drain") for line in calls[send + 1 :]), calls


def test_an_unknown_receipt_resends_the_recorded_tick_without_spending_cadence(
    harness: Harness,
) -> None:
    # The first run flushed cadence, recorded its id, and the send failed
    # before the queue held it. The recorded message is the only copy of
    # that work, so an unknown receipt sends it again under the same id
    # instead of clearing the record and flushing a fresh tick.
    failed = harness.run(send=1)
    assert failed.returncode == 1
    state = harness.root / ".tick-hub"
    recorded = (state / "last-message-id").read_text().strip()
    message = (state / "message.txt").read_text()
    assert "ACTION: sweep now" in message

    result = harness.run(receipt=1)
    assert result.returncode == 0, result.stderr
    calls = harness.calls()
    assert calls.count("tick-hub tick") == 1, calls
    assert calls.count(f"--message-id {recorded}") == 2, calls
    assert harness.sent.read_text() == message
    assert (state / "last-message-id").read_text().strip() == recorded


def test_a_resend_that_fails_again_keeps_the_record(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    (state / "message.txt").write_text("tick-hub:\nACTION: sweep now\n")
    result = harness.run(receipt=1, send=1)
    assert result.returncode == 1
    assert "tick-hub tick" not in harness.calls()
    assert "--message-id tick-hub-old" in harness.calls()
    assert (state / "last-message-id").read_text() == "tick-hub-old\n"


@pytest.mark.parametrize("reached", ["no", "unproven"])
def test_a_failed_receipt_resends_the_recorded_tick(harness: Harness, reached: str) -> None:
    # A failed filing that never reached the pane, or may not have, is
    # sent again under the same id, which rechecks arrival before
    # requeueing. A send that still ends failed keeps the record.
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    (state / "message.txt").write_text("tick-hub:\nACTION: sweep now\n")
    result = harness.run(receipt=76, reached=reached, send=76 if reached == "unproven" else None)
    assert result.returncode == (76 if reached == "unproven" else 0), result.stderr
    assert "tick-hub tick" not in harness.calls()
    assert "--message-id tick-hub-old" in harness.calls()
    assert "ACTION: sweep now" in harness.sent.read_text()
    assert (state / "last-message-id").read_text() == "tick-hub-old\n"


def test_a_failed_tick_that_reached_the_pane_is_not_resent(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    (state / "message.txt").write_text("tick-hub:\nACTION: old\n")
    result = harness.run(receipt=76, reached="yes")
    assert result.returncode == 0, result.stderr
    assert "tick-hub tick" in harness.calls()
    assert "--message-id tick-hub-old" not in harness.calls()
    assert (state / "last-message-id").read_text().strip() != "tick-hub-old"
