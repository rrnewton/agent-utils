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
  receipt) exit "${FAKE_RECEIPT:-1}" ;;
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
HEALTH: gate fresh 1m old
HEALTH: build stale 2h old
HEALTH: probe missing no file matched
NOTE: ops-state: ok (fresh)
[tick-hub: sweep · every 30m]
NOTE: sweep: nothing else
ACTION: sweep now
ACTION: then report
[tick-hub: quiet · every tick]
NOTE: quiet: nothing due
SUPPRESSED: quiet: held by a flag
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

    def run(self, *args: str, receipt: int | None = None) -> subprocess.CompletedProcess[str]:
        env = {
            **os.environ,
            "FAKE_LOG": str(self.log),
            "FAKE_SENT": str(self.sent),
            "FAKE_TICK_OUTPUT": str(self.output),
        }
        if receipt is not None:
            env["FAKE_RECEIPT"] = str(receipt)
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
    for absent in ("fresh", "NOTE:", "SUPPRESSED:", "quiet"):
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


@pytest.mark.parametrize("receipt", [0, 1, 65, 76])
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
    quiet.output.write_text("HEALTH: gate fresh 1m old\nNOTE: nothing due\n")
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
