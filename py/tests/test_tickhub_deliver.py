"""The tick-deliver template (#3014), driven with scripted fakes.

No real queue and no real tick: a fake ``agentctl`` answers the receipt
exit code a test names and records every call, and a fake ``tick-hub``
prints the tick a test names. That is the whole contract the shell
template has with either tool.
"""

from __future__ import annotations

import fcntl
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
if [ -n "${FAKE_TICK_ERROR:-}" ]; then echo "$FAKE_TICK_ERROR" >&2; fi
exit "${FAKE_TICK:-0}"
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
        tick: int | None = None,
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
        if tick is not None:
            env["FAKE_TICK"] = str(tick)
            env["FAKE_TICK_ERROR"] = "tick-hub: config is broken"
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
    # before the queue held it. The recorded message is that work, so
    # an unknown receipt sends it again under the same id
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


@pytest.mark.parametrize("flag", ["-h", "--help"])
def test_help_runs_no_tick_and_creates_no_state(harness: Harness, flag: str) -> None:
    # Asking for help used to name an agent called --help, flush a real
    # tick, and queue the work to it.
    result = harness.run(flag)
    assert result.returncode == 0, result.stderr
    assert "Usage: bin/tick-deliver" in result.stdout
    assert "ops-manager.yaml" in result.stdout
    assert "Exit status" in result.stdout
    assert harness.calls() == ""
    assert not (harness.root / ".tick-hub").exists()


@pytest.mark.parametrize(
    "args",
    [
        ("a", "ops.yaml", ".tick-hub", "extra"),
        ("",),
        ("a", ""),
        ("a", "ops.yaml", ""),
        ("--json",),
        ("-x",),
        ("a", "-ops.yaml"),
        ("a", "ops.yaml", "-state"),
        ("--help", "ops.yaml"),
        ("-h", "ops.yaml", ".tick-hub"),
        ("a", "--help"),
    ],
)
def test_a_line_the_script_cant_use_is_refused_before_anything_runs(
    harness: Harness, args: tuple[str, ...]
) -> None:
    result = harness.run(*args)
    assert result.returncode == 2
    assert "--help" in result.stderr
    assert harness.calls() == ""
    assert not (harness.root / ".tick-hub").exists()


def test_a_health_name_cant_hide_or_invent_its_status(harness: Harness) -> None:
    # A health name is free text from the config. Trusting the third
    # word dropped "nightly build" while it was stale and delivered an
    # ok check for carrying "stale" in its name, so these names carry
    # every lookalike the fixed tail has to outread, a fake detail
    # field included.
    harness.output.write_text(
        'HEALTH: nightly build stale age_secs=7200 threshold_secs=3600 detail=""\n'
        'HEALTH: cache stale ok age_secs=60 threshold_secs=3600 detail=""\n'
        'HEALTH: x stale age_secs=1 threshold_secs=2 detail="y" ok '
        'age_secs=60 threshold_secs=3600 detail=""\n'
        'HEALTH: the missing probe missing age_secs=NA threshold_secs=60 '
        'detail="no \"file\" yet"\n'
        'HEALTH: plain ok age_secs=1 threshold_secs=60 detail="stale missing"\n'
    )
    result = harness.run()
    assert result.returncode == 0, result.stderr
    sent = harness.sent.read_text()
    assert "nightly build stale" in sent
    assert "the missing probe missing" in sent
    assert "cache stale ok" not in sent
    assert "detail=\"y\" ok" not in sent
    assert "plain ok" not in sent


def test_a_line_this_copy_doesnt_know_is_delivered_not_dropped(
    harness: Harness,
) -> None:
    harness.output.write_text(
        "[tick-hub: sweep · every 30m]\n"
        "FUTURE: something needs attention\n"
        "HEALTH: broken line\n"
        'HEALTH: no tail stale age_secs=9 detail=""\n'
        'HEALTH: odd age stale age_secs=soon threshold_secs=60 detail=""\n'
        "ACTION:no space after the colon\n"
        "[tick-hub: quiet · every tick]\n"
        "NOTE: nothing due\n"
        "\n"
    )
    result = harness.run()
    assert result.returncode == 0, result.stderr
    sent = harness.sent.read_text()
    for line in (
        "FUTURE: something needs attention",
        "HEALTH: broken line",
        "HEALTH: no tail",
        "HEALTH: odd age",
        "ACTION:no space",
    ):
        assert f"unrecognised tick line: {line}" in sent, sent
    assert "[tick-hub: sweep" in sent
    assert "quiet" not in sent
    assert "NOTE:" not in sent


def test_a_held_tick_finishes_under_its_own_id(
    harness: Harness,
) -> None:
    # Cadence is spent inside tick-hub, so work lost between the flush
    # and the send doesn't come back with a fresh tick. A directory
    # wearing message.txt's name stands in for that failure here.
    state = harness.root / ".tick-hub"
    (state / "message.txt").mkdir(parents=True)
    failed = harness.run()
    assert failed.returncode == 2
    assert "message.txt isn't a regular file" in failed.stderr
    # The state is judged before the tick, so this shape never flushes.
    assert "tick-hub tick" not in harness.calls()
    (state / "message.txt").rmdir()

    (state / "pending-tick.txt").write_text("ACTION: sweep now\n")
    (state / "pending-tick-id").write_text("tick-hub-held\n")
    result = harness.run()
    assert result.returncode == 0, result.stderr
    calls = harness.calls()
    assert "tick-hub tick" not in calls, calls
    assert "--message-id tick-hub-held" in calls
    assert "ACTION: sweep now" in harness.sent.read_text()
    assert (state / "last-tick.txt").read_text() == "ACTION: sweep now\n"
    assert (state / "last-message-id").read_text() == "tick-hub-held\n"


def test_a_write_failure_after_the_flush_keeps_the_pending_tick(
    harness: Harness,
) -> None:
    # The failure has to land after tick-hub persisted its cadence:
    # deliver.txt.tmp as a directory refuses the extraction's write.
    state = harness.root / ".tick-hub"
    (state / "deliver.txt.tmp").mkdir(parents=True)
    harness.output.write_text("ACTION: sweep now\n")
    failed = harness.run()
    assert failed.returncode == 2
    assert "the flushed tick is kept" in failed.stderr
    held = (state / "pending-tick-id").read_text().strip()
    assert (state / "pending-tick.txt").read_text() == "ACTION: sweep now\n"
    assert "agentctl send" not in harness.calls()

    (state / "deliver.txt.tmp").rmdir()
    harness.output.write_text("ACTION: a different, fresher tick\n")
    result = harness.run()
    assert result.returncode == 0, result.stderr
    calls = harness.calls()
    assert calls.count("tick-hub tick") == 1, calls
    assert f"--message-id {held}" in calls
    assert "ACTION: sweep now" in harness.sent.read_text()
    assert "fresher" not in harness.sent.read_text()


def test_a_quiet_pending_tick_clears_without_a_fresh_one(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "pending-tick.txt").write_text("NOTE: nothing due\n")
    (state / "pending-tick-id").write_text("tick-hub-held\n")
    result = harness.run()
    assert result.returncode == 0, result.stderr
    assert harness.calls().count("tick-hub tick") == 0
    assert "agentctl send" not in harness.calls()
    assert not (state / "pending-tick.txt").exists()
    assert not (state / "pending-tick-id").exists()
    assert not (state / "last-message-id").exists()


@pytest.mark.parametrize("receipt", [0, 65])
def test_a_terminal_receipt_clears_its_own_pending_tick_only(
    harness: Harness, receipt: int
) -> None:
    # The pending tick stands until its message is proved terminal,
    # so the run that clears the record must not deliver it again.
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    (state / "message.txt").write_text("tick-hub:\nACTION: old\n")
    (state / "pending-tick.txt").write_text("ACTION: old\n")
    (state / "pending-tick-id").write_text("tick-hub-old\n")
    harness.output.write_text("ACTION: fresh\n")
    result = harness.run(receipt=receipt)
    assert result.returncode == 0, result.stderr
    assert "ACTION: fresh" in harness.sent.read_text()
    assert "ACTION: old" not in harness.sent.read_text()
    assert "--message-id tick-hub-old" not in harness.calls()


def test_distinct_pending_work_stands_beside_a_terminal_record(
    harness: Harness,
) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    (state / "pending-tick.txt").write_text("ACTION: distinct\n")
    (state / "pending-tick-id").write_text("tick-hub-held\n")
    result = harness.run(receipt=0)
    assert result.returncode == 0, result.stderr
    assert "tick-hub tick" not in harness.calls()
    assert "--message-id tick-hub-held" in harness.calls()
    assert "ACTION: distinct" in harness.sent.read_text()


def test_a_missing_message_is_rebuilt_from_its_pending_tick(
    harness: Harness,
) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    (state / "pending-tick.txt").write_text("ACTION: sweep now\n")
    (state / "pending-tick-id").write_text("tick-hub-old\n")
    result = harness.run(receipt=1)
    assert result.returncode == 0, result.stderr
    assert "tick-hub tick" not in harness.calls()
    assert "--message-id tick-hub-old" in harness.calls()
    assert "ACTION: sweep now" in harness.sent.read_text()


def test_no_message_and_no_pending_tick_clears_the_record(
    harness: Harness,
) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "last-message-id").write_text("tick-hub-old\n")
    harness.output.write_text("ACTION: fresh\n")
    result = harness.run(receipt=1)
    assert result.returncode == 0, result.stderr
    assert "no message to resend" in result.stderr
    assert "ACTION: fresh" in harness.sent.read_text()


def test_another_run_holding_the_state_is_refused(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    with (state / ".tick-deliver.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        result = harness.run()
        assert result.returncode == 2
        assert "another tick-deliver holds" in result.stderr
        assert harness.calls() == ""
    assert harness.run().returncode == 0
    assert "tick-hub tick" in harness.calls()


@pytest.mark.parametrize(
    "name,content",
    [
        ("last-message-id", ""),
        ("last-message-id", "two words\n"),
        ("last-message-id", "one\ntwo\n"),
        ("last-message-id", " tick-hub-old\n"),
        ("pending-tick-id", "not an id\n"),
    ],
)
def test_a_record_that_isnt_one_id_spends_no_cadence(
    harness: Harness, name: str, content: str
) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / name).write_text(content)
    if name == "pending-tick-id":
        (state / "pending-tick.txt").write_text("ACTION: held\n")
    result = harness.run()
    assert result.returncode == 2
    assert name in result.stderr
    assert "tick-hub tick" not in harness.calls()
    assert "agentctl send" not in harness.calls()


def test_a_pending_tick_without_its_id_is_refused(harness: Harness) -> None:
    state = harness.root / ".tick-hub"
    state.mkdir()
    (state / "pending-tick.txt").write_text("ACTION: held\n")
    result = harness.run()
    assert result.returncode == 2
    assert "pending-tick-id" in result.stderr
    assert "tick-hub tick" not in harness.calls()


@pytest.mark.parametrize(
    "name",
    ["last-message-id", "pending-tick.txt", "message.txt", "deliver.txt", "last-tick.txt"],
)
def test_a_directory_wearing_a_state_files_name_is_refused(
    harness: Harness, name: str
) -> None:
    # A rename into a directory succeeds, so these shapes used to read
    # as a published message or record that no later run could find.
    state = harness.root / ".tick-hub"
    (state / name).mkdir(parents=True)
    result = harness.run()
    assert result.returncode == 2
    assert name in result.stderr
    assert harness.calls() == ""


def test_a_state_path_that_is_a_file_is_refused(harness: Harness) -> None:
    (harness.root / ".tick-hub").write_text("not a directory\n")
    result = harness.run()
    assert result.returncode == 2
    assert "state directory" in result.stderr
    assert harness.calls() == ""


def test_a_failed_tick_keeps_its_output_and_holds_nothing(
    harness: Harness,
) -> None:
    # tick-hub persists its cadence only on success, so a failed tick
    # owes a fresh one rather than a recovery of half its lines.
    harness.output.write_text("ACTION: half a tick\n")
    failed = harness.run(tick=2)
    assert failed.returncode == 2
    assert "tick-hub failed (exit 2)" in failed.stderr
    assert "config is broken" in failed.stderr
    state = harness.root / ".tick-hub"
    assert (state / "last-tick.txt").read_text() == "ACTION: half a tick\n"
    assert not (state / "pending-tick.txt").exists()
    assert not (state / "pending-tick-id").exists()
    assert "agentctl send" not in harness.calls()

    harness.output.write_text("ACTION: fresh\n")
    assert harness.run().returncode == 0
    assert harness.calls().count("tick-hub tick") == 2
    assert "ACTION: fresh" in harness.sent.read_text()
