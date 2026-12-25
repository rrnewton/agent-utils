"""The judgements and cleanup behind the headless Muse drill.

The drill itself needs a built binary and a live model, so it runs by
hand. These cases drive it against a fake agentctl that answers in the
shapes the Rust producers write -- the status row a start returns,
send arrays and their recipient, doctor's headless detail at either
exit, a pending cancel, and a stop with its archive --
because what can't wait for a live run is whether the drill passes on
evidence it never checked, or removes a root whose lane may still run.
"""

from __future__ import annotations

import importlib.util
import json
import os
import signal
import stat
import shutil
import subprocess
import tempfile
import time
import sys
from collections.abc import Iterator
from pathlib import Path
from types import ModuleType

import pytest

@pytest.fixture
def tmp_path() -> Iterator[Path]:
    """A short root, because a Unix socket path holds fewer than 108 bytes.

    pytest's own tmp_path carries the test's name, which puts the
    lane's control socket past what the producer accepts -- the very
    refusal one case below judges on purpose.
    """
    path = Path(tempfile.mkdtemp(prefix="d"))
    yield path
    shutil.rmtree(path, ignore_errors=True)


AU_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = AU_ROOT / "scripts" / "headless-muse-drill.py"

FAKE = r'''
import json, os, signal, sys, time
from pathlib import Path
SCENARIO = __SCENARIO__
HERE = Path(__file__).resolve().parent
state_path = HERE / "state.json"
state = json.loads(state_path.read_text()) if state_path.exists() else {
    "phase": "fresh", "doctor": 0, "interrupt": 0, "stop": 0,
    "note_receipts": 0, "calls": []}
args = sys.argv[1:]
globals_ = {}
while args and args[0].startswith("--"):
    globals_[args[0]] = args[1]; args = args[2:]
registry = Path(globals_["--registry"]); words = args
lane = words[1] if len(words) > 1 else ""
state["calls"].append({"words": words, "registry": str(registry),
    "globals": globals_, "cwd": os.getcwd(), "stdin": sys.stdin.read(),
    "env": {k: os.environ.get(k) for k in
            ("HERDR_BIN", "HERDR_SOCKET_PATH", "HERDR_PANE_ID",
             "HERDR_WORKSPACE_ID", "AGENTCTL_HOME", "AGENTCTL_REGISTRY",
             "AGENTCTL_AGENT", "AGENTCTL_WRKSLOTS_BIN",
             "AGENTCTL_TERM_BACKEND", "AGENTCTL_MUSE_BIN",
             "AGENTCTL_HEADLESS_CGROUP", "AGENTCTL_ALLOW_STALE",
             "AGENTCTL_TARGET_LOCK_ROOT", "AGENTCTL_CHAT_BRIDGE_INDEX",
             "AGENTCTL_TABS_DEFAULT_TIMER",
             "AGENTCLOUD_SESSION_ID", "TMUX", "TMUX_PANE",
             "WRKSLOTS_BOX", "WRKSLOTS_SLOT", "WRKSLOTS_PROJECT_ROOT",
             "SUBAGENTS_HERDR_WORKSPACE")}})
def save(): state_path.write_text(json.dumps(state))
def out(body, code=0, raw=None):
    save(); print(raw if raw is not None else json.dumps(body))
    raise SystemExit(code)
def outcome():
    if state["phase"] == "fresh": return None
    if state["phase"] == "done":
        return SCENARIO.get("slow_outcome", "interrupted")
    return "error" if SCENARIO.get("echo") == "error" else "completed"
def wrapper():
    busy = state["phase"] == "busy"
    body = {"ok": True, "status": "busy" if busy else "idle", "busy": busy,
        "turn": 2 if state["phase"] in ("busy", "done") else
                1 if state["phase"] == "echo" else 0,
        "generation": 1, "session": "sess-1", "session_pending": False,
        "session_unpersisted": False, "wrapper_pid": 111, "harness_pid": 222,
        # A started input has left `current`; the slow turn is the
        # running one and nothing is written beside it.
        "current": None, "running_turn": "turn-slow" if busy else None,
        "unsettled_turn": None, "last_seq": 9, "stopping": None,
        "held": False, "approvals_pending": 0, "relaunch_pending": False,
        "writer_sweep": "own-session"}
    if SCENARIO.get("status") == "busy-incoherent" and busy:
        body["current"] = "drill-echo-1"; body["unsettled_turn"] = "turn-stale"
        body["stopping"] = "stop-request"
    if SCENARIO.get("status") == "incoherent":
        body["held"] = True; body["approvals_pending"] = 4
        body["harness_pid"] = None; body["session"] = "other-session"
    if SCENARIO.get("types") == "wrapper":
        # JSON types Python's == would mix: 1 for true, 0 for false,
        # false for a zero count.
        body["ok"] = 1; body["held"] = 0; body["approvals_pending"] = False
    return body
def status(name=None):
    name = name or lane
    busy = state["phase"] == "busy"
    ended = outcome()
    directory = registry / "agents" / name
    body = {"name": name, "adapter": "harness-wrapper", "mode": "headless",
        "harness": "muse", "lifecycle": "running", "backend": "none",
        "paused": False, "cwd": str(registry.parent / "cwd"),
        "model": "live-model", "declared_model": "live-model",
        "declared_effort": "low", "pane_id": None, "tab_id": None,
        "workspace_id": None, "queue": str(directory / "queue"),
        "event_log": str(directory / "events"), "last_harness_exit": None,
        "agent_status": "working" if busy else "idle",
        "wrapper": wrapper(), "session": "sess-1",
        "queue_state": {"pending": 0, "inflight": 0, "failed": 0,
                        "oldest_pending_age_seconds": None},
        "last_turn_end_outcome": ended,
        "last_turn_end_at": 1765400000.0 if ended else None,
        "idle_seconds": 1.0 if ended and not busy else None,
        "idle_source": "headless-events" if ended else "unknown"}
    if SCENARIO.get("status") == "dead":
        body["agent_status"] = "dead"; body["wrapper"] = None
        body["probe_error"] = "the headless wrapper is not running"
    if SCENARIO.get("status") == "null":
        body["agent_status"] = SCENARIO.get("agent_status", "taken-over")
        body["wrapper"] = None
    if SCENARIO.get("status") == "incoherent":
        body["agent_status"] = "dead"; body["lifecycle"] = "stopped"
        body["harness"] = "codex"; body["cwd"] = "/somewhere/else"
        body["declared_model"] = "other-model"
        body["queue_state"] = {"pending": 7, "inflight": 3, "failed": 2,
                               "oldest_pending_age_seconds": 9}
        body["last_harness_exit"] = {"code": 1}
    if SCENARIO.get("types") == "queue":
        body["paused"] = 0
        body["queue_state"] = {"pending": False, "inflight": 0.0,
                               "failed": False,
                               "oldest_pending_age_seconds": None}
    return body
verb = words[0]
if verb == "start":
    if SCENARIO.get("start") == "fail":
        save(); print("agentctl: the harness died", file=sys.stderr); raise SystemExit(75)
    if SCENARIO.get("start") == "empty": out({})
    if SCENARIO.get("start") == "other": out({"name": "other", "lifecycle": "stopped"})
    if SCENARIO.get("start") == "inf":
        out(None, raw='{"name": "x", "weird": 1e999}')
    if SCENARIO.get("start") == "deep":
        out(None, raw='{"x": ' + "[" * 1000 + "]" * 1000 + "}")
    body = status(); body["brief_message_id"] = None
    body["wrapper_launched_pid"] = 111; body["next"] = f"agentctl console {lane}"
    if SCENARIO.get("start") == "brief": body["brief_message_id"] = "brief-1"
    out(body)
if verb == "status":
    if SCENARIO.get("status") == "nonjson":
        save(); print("not json"); raise SystemExit(0)
    if SCENARIO.get("status") == "duplicate":
        save(); print('{"name": "%s", "name": "%s", "wrapper": null}' % (lane, lane)); raise SystemExit(0)
    if SCENARIO.get("status") == "missing-busy":
        body = status(); del body["wrapper"]["busy"]; out(body)
    if SCENARIO.get("status") == "wrong-lane":
        body = status(); body["name"] = "other"; out(body)
    if SCENARIO.get("status") == "huge-stderr":
        save(); sys.stderr.write("x" * 300000); print(json.dumps(status())); raise SystemExit(0)
    body = status()
    # The CLI layer adds gardening state to a status, never to a start.
    body["tab_hygiene"] = {"state": "off", "via": "none"}
    out(body)
if verb == "doctor":
    state["doctor"] += 1
    name = state["calls"][0]["words"][1]
    dirty = SCENARIO.get("doctor") == "after" and state["doctor"] > 1
    head = {"session": "sess-1", "session_pending": False, "harness": "muse",
        "lifecycle": "running", "paused": False, "viewer": None,
        "viewer_state": None, "wrapper": wrapper(),
        "queue_state": {"pending": 0, "inflight": 0, "failed": 0},
        "last_outcome": "interrupted" if state["doctor"] > 1 else None,
        "last_error": None, "turn": 2 if state["doctor"] > 1 else 0,
        "last_harness_exit": None}
    body = {"clean": not dirty,
        "records": [{"name": name, "adapter": "harness-wrapper",
            "pane_id": None,
            "findings": ["headless-turn-failed"] if dirty else [],
            "headless": head}],
        "registry": [], "native_session_duplicates": [],
        "shared_terminals": [], "workspace": [], "journals": []}
    if SCENARIO.get("doctor") == "other":
        body["records"][0]["name"] = "other"
    if SCENARIO.get("doctor") == "lists":
        body["registry"] = [{"finding": "chat-skill-link"}]
        body["native_session_duplicates"] = [{"session": "sess-1"}]
        body["workspace"] = [{"finding": "label-collision", "tab_id": "w1:t1"}]
        body["journals"] = [{"old": name, "new": "other"}]
        body["shared_terminals"] = [{"agent": name}]
    if SCENARIO.get("doctor") == "detail":
        head["lifecycle"] = "stopped"; head["harness"] = "codex"
        head["viewer"] = "w1:t9"
        head["queue_state"] = {"pending": 7, "inflight": 3, "failed": 2}
        head["last_error"] = {"class": "quota"}; head["wrapper"] = None
        body["records"][0]["adapter"] = "herdr"
        body["records"][0]["pane_id"] = "w1:p1"
    if SCENARIO.get("types") == "doctor":
        head["paused"] = 0
        head["queue_state"] = {"pending": False, "inflight": 0.0,
                               "failed": False}
    if dirty:
        # The producer's own shape: exit 1, findings early, and a
        # long report after them.
        head["wrapper"] = dict(wrapper(), pad="x" * 3000)
        body["workspace"] = [{"finding": "unmanaged-tab",
            "tab_id": f"w1:t{i}", "label": "y" * 40} for i in range(30)]
        out(body, 1)
    out(body)
if verb == "send":
    message = words[words.index("--message-id") + 1]
    if SCENARIO.get("signal") == "send":
        save(); os.kill(os.getpid(), signal.SIGINT)
    if SCENARIO.get("signal") == "term":
        save(); time.sleep(60)
    if message == "drill-echo-1": state["phase"] = "echo"
    if message == "drill-slow-1" and SCENARIO.get("slow") != "never":
        state["phase"] = "busy"
    queued = "--queue-only" in words
    outcome_name = "pending" if queued else "delivered"
    body = {"message_id": message,
        "delivered": [] if queued else [message], "quarantined": [],
        "pending": [message] if queued else [], "superseded": [],
        "blocked": ("the headless agent has not started every input yet; "
            "it is between tool calls or running a long one "
            "(see agentctl tail)") if queued else None,
        "outcome": outcome_name, "agent": lane,
        "recipient": {"agent": lane, "pane": None,
                      "token": "sha256:0123456789ab"}}
    if queued: body["receipt"] = f"agentctl receipt {lane} {message}"
    if SCENARIO.get("send") == "incoherent":
        body["delivered"], body["pending"] = body["pending"], body["delivered"]
        body["quarantined"] = [message]
        body["blocked"] = "the queue could not be read"
        body["recipient"] = {"agent": "other", "pane": "w1:p1",
                             "token": "sha256:ffffffffff"}
        del body["agent"]
    if SCENARIO.get("send") == "wrong-id": body["message_id"] = "somebody-elses"
    # The producer prints the receipt line on stderr before the wait.
    print(json.dumps({"agent": lane, "message_id": message,
        "outcome": "pending", "queued": True,
        "receipt": f"agentctl receipt {lane} {message}"}), file=sys.stderr)
    out(body)
if verb == "receipt":
    message = words[2]
    states = {"delivered": (0, "no: it was delivered"),
        "pending": (75, "no: it is still queued"),
        "inflight": (75, "no: it is in flight with the wrapper"),
        "held": (75, "no: it is held by a delivery order, and the wrapper "
                     "delivers it when that order allows; the reason names "
                     "what has to change first, and a failed barrier needs "
                     "an operator"),
        "failed": (76, "decide by reading the agent's transcript: "
                       "its journal records no pane"),
        "cancelled": (65, "only if still wanted: it was set aside untyped")}
    if message == "drill-note-1":
        state["note_receipts"] += 1
        if SCENARIO.get("cancel") == "pending-forever":
            state_name = "pending"
        elif SCENARIO.get("cancel") in ("pending", "inflight", "held", "moving-cancelled", "moving-error", "error-forever") and state["note_receipts"] < 2:
            state_name = SCENARIO["cancel"] if SCENARIO["cancel"] in ("inflight", "held") else "pending"
        elif SCENARIO.get("cancel") in ("moving-cancelled", "moving-error") and state["note_receipts"] < 3:
            state_name = SCENARIO["cancel"]
        elif SCENARIO.get("cancel") == "error-forever":
            state_name = "moving-error"
        elif SCENARIO.get("receipt") == "cancelled":
            state_name = "failed"
        else:
            state_name = "cancelled"
    else:
        state_name = "failed" if SCENARIO.get("receipt") == "echo" else "delivered"
    if state_name == "moving-error":
        # The rename landed between the producer's two unlocked reads,
        # so it opened a path that no longer stands and printed no
        # document at all.
        print("agentctl: queue copy drill-note-1.json vanished while "
              "the receipt read it", file=sys.stderr)
        save(); raise SystemExit(1)
    if state_name == "moving-cancelled":
        out({"message_id": message, "sender": "unknown", "pane": None,
             "record": str(registry / "agents" / lane / "queue" / "cancelled"
                           / f"{message}.json"),
             "recipient_agent": lane, "recipient_token": "sha256:0123456789ab",
             "state": "cancelled", "reason": "cancelled",
             "detail": "drill receipt check",
             "resend": "only if still wanted: it was set aside untyped",
             "agent": lane}, 65)
    code, resend = states[state_name]
    body = {"message_id": message, "state": state_name, "resend": resend,
         "agent": lane,
         "recipient_agent": "other" if SCENARIO.get("receipt") == "incoherent" else lane,
         "recipient_token": "sha256:0123456789ab"}
    if state_name in ("pending", "inflight", "held"):
        # In transit the producer answers with the queue reader's own
        # document, pane and deadline standing as null, where the
        # settled phases below keep the slim one.
        where = "inflight" if state_name == "inflight" else "inbox"
        body.update({"sender": "unknown", "pane": None,
            "record": str(registry / "agents" / lane / "queue" / where
                          / f"{message}.json"),
            "queued_at": 1798165000.25, "deadline": None})
        if state_name != "inflight":
            body.update({"reason": "a barrier stands" if state_name == "held" else None,
                         "blocked_reason": None, "blocked_passes": None})
    out(body, code)
if verb == "cancel":
    outcome_name = {"pending": "pending", "pending-forever": "pending",
        "inflight": "pending", "held": "pending",
        "moving-cancelled": "pending", "moving-error": "pending",
        "error-forever": "pending",
        "too-late": "too_late"}.get(SCENARIO.get("cancel"), "set_aside")
    out({"name": lane, "message_id": words[2],
         "reason": "somebody else's reason"
             if SCENARIO.get("cancel") == "incoherent" else "drill receipt check",
         "outcome": outcome_name})
if verb == "interrupt":
    state["interrupt"] += 1
    if state["interrupt"] == 1:
        state["phase"] = "done"
        turn = "turn-note" if SCENARIO.get("interrupt") == "wrong" else "turn-slow"
        out({"name": lane, "op": "interrupt",
             "answer": {"ok": True, "request_id": "agentctl-interrupt-1",
                        "turn_id": turn, "response": {}, "follow": None}})
    save()
    refusal = (f"agentctl: {lane}: the wrapper refused interrupt: no turn "
               "is running; nothing was interrupted and the queue was not "
               "held [class=no_running_turn]")
    if SCENARIO.get("interrupt") == "other":
        print(f"agentctl: {lane}: the wrapper is unreachable", file=sys.stderr)
    elif SCENARIO.get("interrupt") == "spoof":
        print("agentctl: warning: an earlier log line said "
              f"{lane}: the wrapper refused interrupt: no turn is running; maybe",
              file=sys.stderr)
        print(f"agentctl: {lane}: the wrapper is unreachable "
              "[class=no_running_turn]", file=sys.stderr)
        print('{"not": "judged"}')
    elif SCENARIO.get("interrupt") == "stdout":
        print(refusal)
    else:
        print(refusal, file=sys.stderr)
    raise SystemExit(75)
if verb == "tail":
    save()
    if SCENARIO.get("tail") == "huge": sys.stdout.write("x" * 5000000)
    elif SCENARIO.get("tail") != "empty": print("turn completed; drill echo ok")
    raise SystemExit(0)
if verb == "stop":
    state["stop"] += 1
    if SCENARIO.get("signal") == "stop" and state["stop"] == 1:
        save(); os.kill(os.getpid(), signal.SIGINT)
    if SCENARIO.get("signal") == "stop-term" and state["stop"] == 1:
        save(); os.kill(os.getpid(), signal.SIGTERM)
    if SCENARIO.get("stop") == "fail":
        save(); print("agentctl: the wrapper did not answer", file=sys.stderr); raise SystemExit(75)
    if SCENARIO.get("stop") == "empty": out({})
    if SCENARIO.get("stop") == "other":
        out({"name": "other", "archive": "/elsewhere",
             "wrapper_asked_to_stop": False, "stop_recorded": False})
    if SCENARIO.get("stop") == "swap":
        root = registry.parent; victim = HERE / "victim"; victim.mkdir(exist_ok=True)
        root.rename(HERE / "moved-root"); root.symlink_to(victim)
    asked = SCENARIO.get("stop") != "unproved"
    typed = SCENARIO.get("types") == "stop"
    out({"name": lane, "archive": str(registry / "archive" / f"{lane}-123-111"),
         "wrapper_asked_to_stop": asked, "stop_recorded": False,
         "session": "sess-1", "pane_closed": 0 if typed else False,
         "tab_closed": 0.0 if typed else False,
         "note": ("if a systemd unit ran the wrapper, disable it so it does "
             "not start a wrapper for a missing record: systemctl --user "
             f"disable agentctl-headless-{lane}.service")})
save(); print(f"fake: no {verb}", file=sys.stderr); raise SystemExit(2)
'''

def _fake(tmp_path: Path, **scenario: str) -> Path:
    path = tmp_path / "agentctl"
    path.write_text("#!/usr/bin/env python3\n"
                    + FAKE.replace("__SCENARIO__", repr(scenario)))
    path.chmod(0o755)
    return path


def _state(tmp_path: Path) -> dict[str, object]:
    path = tmp_path / "state.json"
    return json.loads(path.read_text()) if path.exists() else {"calls": []}


def _calls(tmp_path: Path) -> list[str]:
    calls = _state(tmp_path)["calls"]
    assert isinstance(calls, list)
    return [call["words"][0] for call in calls]


def _run(tmp_path: Path, *extra: str, scenario: dict[str, str] | None = None,
         root: Path | None = None, binary: Path | None = None,
         model: str = "live-model",
         env: dict[str, str] | None = None,
         stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    agentctl = binary if binary is not None else _fake(tmp_path, **(scenario or {}))
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--agentctl", str(agentctl),
         "--root", str(root if root is not None else tmp_path / "root"),
         "--model", model, *extra],
        capture_output=True, text=True, timeout=60, input=stdin,
        env={**os.environ, **(env or {})},
        preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL))


def _script() -> ModuleType:
    spec = importlib.util.spec_from_file_location("headless_muse_drill", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_a_clean_drill_stops_before_it_reports(tmp_path: Path) -> None:
    done = _run(tmp_path, "--clean", stdin="SECRET-STDIN\n", env={
        "HERDR_PANE_ID": "w1:p1", "HERDR_WORKSPACE_ID": "w1",
        "AGENTCTL_AGENT": "coordinator", "AGENTCTL_HOME": "/elsewhere",
        "AGENTCTL_WRKSLOTS_BIN": "/elsewhere/wrkslots",
        # The routing that used to reach the lane whole: a tmux
        # backend (an invalid one refuses every command, the stop
        # included), its pane, a box identity a slotless wrapper
        # doesn't scrub, and the agentctl overrides.
        "AGENTCTL_TERM_BACKEND": "bogus", "TMUX_PANE": "%7",
        "TMUX": "/tmp/tmux,1,1", "WRKSLOTS_BOX": "coordinator",
        "WRKSLOTS_SLOT": "shadow", "WRKSLOTS_PROJECT_ROOT": "/elsewhere",
        "AGENTCTL_MUSE_BIN": "/elsewhere/muse",
        "AGENTCTL_HEADLESS_CGROUP": "off", "AGENTCTL_ALLOW_STALE": "1",
        "AGENTCTL_TARGET_LOCK_ROOT": "/elsewhere/locks",
        "AGENTCTL_CHAT_BRIDGE_INDEX": "/elsewhere/index",
        "AGENTCTL_TABS_DEFAULT_TIMER": "1",
        "AGENTCLOUD_SESSION_ID": "session", "SUBAGENTS_HERDR_WORKSPACE": "w1"})
    assert done.returncode == 0, done.stderr
    evidence = json.loads(done.stdout)
    assert evidence["schema"] == "headless-muse-drill/v1"
    assert evidence["cleaned"] is True
    assert evidence["stop"]["wrapper_asked_to_stop"] is True
    assert evidence["start"]["wrapper_launched_pid"] == 111
    assert evidence["echo_receipt"]["state"] == "delivered"
    assert evidence["cancelled_receipt"]["body"]["state"] == "cancelled"
    assert evidence["interrupt"]["answer"]["turn_id"] == "turn-slow"
    assert not (tmp_path / "root").exists()
    assert _calls(tmp_path)[-1] == "stop"
    calls = _state(tmp_path)["calls"]
    assert isinstance(calls, list)
    for call in calls:
        assert call["env"]["HERDR_BIN"] is None
        assert call["globals"]["--term-backend"] == "herdr"
        assert call["globals"]["--herdr-bin"] == "/bin/false"
        assert call["globals"]["--tmux-bin"] == "/bin/false"
        assert call["env"]["HERDR_PANE_ID"] is None
        assert call["env"]["HERDR_WORKSPACE_ID"] is None
        assert call["env"]["AGENTCTL_AGENT"] is None
        assert call["env"]["AGENTCTL_WRKSLOTS_BIN"] is None
        assert call["stdin"] == ""
        for name in ("AGENTCTL_MUSE_BIN", "AGENTCTL_HEADLESS_CGROUP",
                     "AGENTCTL_ALLOW_STALE", "AGENTCTL_TARGET_LOCK_ROOT",
                     "AGENTCTL_CHAT_BRIDGE_INDEX", "AGENTCLOUD_SESSION_ID",
                     "TMUX", "TMUX_PANE", "WRKSLOTS_BOX", "WRKSLOTS_SLOT",
                     "WRKSLOTS_PROJECT_ROOT", "SUBAGENTS_HERDR_WORKSPACE"):
            assert call["env"][name] is None, name
        # Herdr here too, because the detached wrapper doesn't
        # inherit the flags and keeps ensuring its own tab.
        assert call["env"]["AGENTCTL_TERM_BACKEND"] == "herdr"
        # The drill sets the tab timer off itself, because dropping
        # the AGENTCTL_ family dropped validation's off-switch with it.
        assert call["env"]["AGENTCTL_TABS_DEFAULT_TIMER"] == "0"
        assert call["env"]["AGENTCTL_HOME"].endswith("/root/agentctl-home")
        assert call["registry"].endswith("/root/registry")


def test_the_root_stays_without_clean_and_stays_private(tmp_path: Path) -> None:
    done = _run(tmp_path)
    assert done.returncode == 0, done.stderr
    assert json.loads(done.stdout)["cleaned"] is False
    for name in ("", "registry", "cwd", "agentctl-home"):
        mode = stat.S_IMODE(os.stat(tmp_path / "root" / name).st_mode)
        assert mode == 0o700


@pytest.mark.parametrize("scenario,words", [
    ({"status": "missing-busy"}, "isn't this lane's wrapper"),
    ({"status": "dead"}, "no wrapper answering"),
    ({"status": "wrong-lane"}, "isn't this drill's lane"),
    ({"status": "nonjson"}, "didn't print one JSON object"),
    ({"status": "duplicate"}, "repeated key"),
    ({"doctor": "other"}, "doctor isn't clean fresh"),
    ({"doctor": "after"}, "headless-turn-failed"),
    ({"receipt": "echo"}, "receipt for drill-echo-1 isn't delivered"),
    ({"receipt": "cancelled"}, "receipt for drill-note-1 isn't cancelled"),
    ({"cancel": "too-late"}, "cancel didn't set the queued note aside"),
    ({"interrupt": "wrong"}, "didn't name the running turn"),
    ({"interrupt": "other"}, "refused for another reason"),
    ({"tail": "empty"}, "tail printed no events"),
    ({"send": "wrong-id"}, "didn't answer delivered for this lane"),
    # The evidence around a judged field has to agree with it, and a
    # turn that failed isn't one that echoed.
    ({"echo": "error"}, "the echo turn ended 'error'"),
    ({"slow_outcome": "error"}, "the slow turn ended 'error'"),
    ({"slow_outcome": "completed"}, "the slow turn ended 'completed'"),
    ({"start": "empty"}, "start isn't this drill's lane"),
    ({"start": "other"}, "start isn't this drill's lane"),
    ({"start": "brief"}, "didn't launch this drill's lane"),
    ({"status": "incoherent"}, "isn't this drill's lane"),
    ({"status": "busy-incoherent"}, "isn't this lane's wrapper"),
    ({"doctor": "lists"}, "doctor isn't clean fresh"),
    ({"doctor": "detail"}, "doctor isn't clean fresh"),
    ({"send": "incoherent"}, "didn't answer delivered for this lane"),
    ({"receipt": "incoherent"}, "isn't this lane's"),
    ({"cancel": "incoherent"}, "cancel didn't set the queued note aside"),
    ({"interrupt": "spoof"}, "refused for another reason"),
    ({"interrupt": "stdout"}, "refused for another reason"),
    ({"start": "inf"}, "non-finite number 1e999"),
    ({"start": "deep"}, "nested past"),
    ({"status": "huge-stderr"}, "past the 65536 bytes of stderr"),
    ({"tail": "huge"}, "past the 4194304 bytes of stdout"),
])
def test_unchecked_evidence_no_longer_passes(
        tmp_path: Path, scenario: dict[str, str], words: str) -> None:
    done = _run(tmp_path, "--json", scenario=scenario)
    assert done.returncode == 1
    assert words in done.stderr
    assert "Traceback" not in done.stderr
    document = json.loads(done.stdout)
    assert document["schema"] == "headless-muse-drill-error/v1"
    assert document["exit_code"] == 1
    assert document["message"] in done.stderr
    # Every live failure still stops the lane it started.
    assert _calls(tmp_path)[-1] == "stop"
    assert (tmp_path / "root").exists()


def test_a_stop_that_fails_keeps_the_root_and_says_why(tmp_path: Path) -> None:
    done = _run(tmp_path, "--clean", scenario={"stop": "fail"})
    assert done.returncode == 1
    assert "did not stop" in done.stderr
    assert "approval bypass" in done.stderr
    assert (tmp_path / "root" / "registry").exists()


def test_a_failed_start_still_asks_for_a_stop(tmp_path: Path) -> None:
    done = _run(tmp_path, "--clean", scenario={"start": "fail"})
    assert done.returncode == 1
    assert "exited 75, wanted 0" in done.stderr
    assert _calls(tmp_path) == ["start", "stop"]
    assert not (tmp_path / "root").exists()


def test_cleanup_refuses_a_root_swapped_for_a_link(tmp_path: Path) -> None:
    done = _run(tmp_path, "--clean", scenario={"stop": "swap"})
    assert done.returncode == 1
    assert "isn't the directory this drill created" in done.stderr
    assert (tmp_path / "victim").is_dir()
    assert (tmp_path / "root").is_symlink()


def test_an_interrupt_in_the_work_still_stops_the_lane(tmp_path: Path) -> None:
    done = _run(tmp_path, "--clean", scenario={"signal": "send"})
    assert done.returncode == 130, done.stderr
    assert "interrupted" in done.stderr and "Traceback" not in done.stderr
    assert _calls(tmp_path)[-1] == "stop"
    assert not (tmp_path / "root").exists()


def test_an_interrupt_in_the_stop_gets_one_more_attempt(tmp_path: Path) -> None:
    done = _run(tmp_path, "--clean", scenario={"signal": "stop"})
    assert done.returncode == 130, done.stderr
    assert _calls(tmp_path).count("stop") == 2
    assert not (tmp_path / "root").exists()


@pytest.mark.parametrize("shape", ["empty", "full", "file", "link", "dangling"])
def test_a_root_that_already_exists_does_no_work(tmp_path: Path, shape: str) -> None:
    root = tmp_path / "root"
    if shape in ("empty", "full"):
        root.mkdir()
        if shape == "full":
            (root / "theirs").write_text("keep")
    elif shape == "file":
        root.write_text("keep")
    elif shape == "link":
        (tmp_path / "elsewhere").mkdir()
        root.symlink_to(tmp_path / "elsewhere")
    else:
        root.symlink_to(tmp_path / "gone")
    done = _run(tmp_path, "--clean")
    assert done.returncode == 2
    assert "already exists" in done.stderr and "Traceback" not in done.stderr
    assert _calls(tmp_path) == []
    assert os.path.lexists(root)


@pytest.mark.parametrize("binary", ["missing", "directory", "plain", "fifo"])
def test_a_binary_that_can_not_run_creates_no_root(
        tmp_path: Path, binary: str) -> None:
    path = tmp_path / "binary"
    if binary == "directory":
        path.mkdir()
    elif binary == "plain":
        path.write_text("not executable")
    elif binary == "fifo":
        os.mkfifo(path)
    done = _run(tmp_path, binary=path)
    assert done.returncode == 2
    assert not (tmp_path / "root").exists()


@pytest.mark.parametrize("model", ["", "-x", "a b", "a\tb", "a\x01b"])
def test_a_model_that_is_no_name_creates_no_root(tmp_path: Path, model: str) -> None:
    done = _run(tmp_path, model=model)
    assert done.returncode == 2
    assert not (tmp_path / "root").exists()


@pytest.mark.parametrize("extra", [
    ["--clean", "--clean"], ["--json", "--json"],
    ["--model", "other"], ["--root", "elsewhere"], ["--bogus"], ["extra"],
])
def test_a_bad_line_does_no_work(tmp_path: Path, extra: list[str]) -> None:
    done = _run(tmp_path, *extra)
    assert done.returncode == 2
    assert not (tmp_path / "root").exists()
    assert _calls(tmp_path) == []


def test_the_error_document_needs_the_exact_flag_before_dashes(
        tmp_path: Path) -> None:
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--", "--json"],
        capture_output=True, text=True, timeout=60)
    assert done.returncode == 2 and done.stdout == ""
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--json", "--bogus"],
        capture_output=True, text=True, timeout=60)
    assert done.returncode == 2
    assert json.loads(done.stdout)["exit_code"] == 2


def test_an_abbreviation_the_parser_finished_still_runs(tmp_path: Path) -> None:
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--jso", "--agentctl",
         str(_fake(tmp_path, status="dead")), "--root", str(tmp_path / "root"),
         "--model", "live-model"],
        capture_output=True, text=True, timeout=60)
    assert done.returncode == 1
    assert json.loads(done.stdout)["schema"].endswith("error/v1")


def test_a_missing_parent_and_a_file_parent_refuse(tmp_path: Path) -> None:
    assert _run(tmp_path, root=tmp_path / "gone" / "root").returncode == 2
    (tmp_path / "plain").write_text("x")
    assert _run(tmp_path, root=tmp_path / "plain" / "root").returncode == 2


def test_a_wait_honours_its_whole_deadline(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A fake clock, because a wait that stretched to twice its promise
    # used to pass a case that never measured it, and a wall clock on
    # a hot machine measures the machine.
    module = _script()
    monkeypatch.setattr(module, "WAIT_TIMEOUT", 10.0)
    monkeypatch.setattr(module, "POLL_SECONDS", 1.0)
    clock = {"now": 0.0}

    class _Clock:
        @staticmethod
        def monotonic() -> float:
            return clock["now"]

        @staticmethod
        def sleep(seconds: float) -> None:
            clock["now"] += seconds

    monkeypatch.setattr(module, "time", _Clock)
    drill = module._Drill(agentctl=tmp_path / "agentctl",
                          root=tmp_path / "root", model="live-model",
                          clean=False)
    timeouts: list[float] = []

    def hanging(*words: str, timeout: float | None = None,
                **kwargs: object) -> dict[str, object]:
        assert timeout is not None
        timeouts.append(timeout)
        clock["now"] += timeout  # the command hangs for all it was given
        raise module._DrillError("status didn't answer")

    monkeypatch.setattr(drill, "json_command", hanging)
    with pytest.raises(module._DrillError):
        drill.wait("an idle wrapper", module._Drill.idle)
    assert timeouts == [10.0] and clock["now"] == 10.0
    # And a wait whose polls answer slowly ends at the deadline too,
    # with each status getting only what's left of it.
    clock["now"] = 0.0
    timeouts.clear()
    binary = _fake(tmp_path, slow="never")
    drill = module._Drill(agentctl=binary, root=tmp_path / "root",
                          model="live-model", clean=False)
    drill.create_root()
    drill.session = "sess-1"
    original = module._Drill.json_command

    def slow(self: object, *words: str, timeout: float | None = None,
             **kwargs: object) -> object:
        assert timeout is not None
        timeouts.append(timeout)
        clock["now"] += 4.0
        return original(self, *words, timeout=30.0, **kwargs)

    monkeypatch.setattr(module._Drill, "json_command", slow)
    with pytest.raises(module._DrillError, match="timed out waiting"):
        drill.wait("a named running turn",
                   lambda wrapper: wrapper.get("status") == "busy")
    assert clock["now"] == 10.0
    assert timeouts == [10.0, 5.0]


def test_help_and_evidence_that_can_not_be_written_are_exit_two(
        tmp_path: Path) -> None:
    with open("/dev/full", "w") as full:
        done = subprocess.run([sys.executable, str(SCRIPT), "--help"],
                              stdout=full, stderr=subprocess.PIPE, text=True)
    assert done.returncode == 2 and "cannot write the help" in done.stderr
    binary = _fake(tmp_path)
    with open("/dev/full", "w") as full:
        done = subprocess.run(
            [sys.executable, str(SCRIPT), "--agentctl", str(binary),
             "--root", str(tmp_path / "root"), "--model", "live-model",
             "--clean"], stdout=full, stderr=subprocess.PIPE, text=True,
            timeout=60)
    # The lane stopped and the root went away before the print failed.
    assert done.returncode == 2
    assert "cannot write the drill evidence" in done.stderr
    assert _calls(tmp_path)[-1] == "stop"
    assert not (tmp_path / "root").exists()


def test_the_help_names_the_exits_and_examples() -> None:
    done = subprocess.run([sys.executable, str(SCRIPT), "--help"],
                          capture_output=True, text=True, timeout=60)
    assert done.returncode == 0
    for words in ("Exit 0", "Exit 1", "exit 2", "130", "Examples:",
                  "must not exist yet"):
        assert words in done.stdout


def test_a_command_that_hangs_names_its_timeout(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    module = _script()
    monkeypatch.setattr(module, "COMMAND_TIMEOUT", 0.3)
    binary = tmp_path / "agentctl"
    binary.write_text("#!/usr/bin/env python3\nimport time\ntime.sleep(30)\n")
    binary.chmod(0o755)
    drill = module._Drill(agentctl=binary, root=tmp_path / "root",
                          model="m", clean=False)
    drill.create_root()
    with pytest.raises(module._DrillError, match="didn't answer"):
        drill.json_command("status", drill.lane)


@pytest.mark.parametrize("raw", [b'{"x": NaN}', b'[1, 2]', b'{"x": 1, "x": 2}',
                                 b'\xff', b'{"x": ' + b'1' * 5000 + b'}'])
def test_json_is_judged_whole(raw: bytes) -> None:
    module = _script()
    with pytest.raises(module._DrillError):
        module._parse_json(raw, "status")
    with pytest.raises(module._DrillError, match="past"):
        module._parse_json(b" " * (module._MAX_OUTPUT + 1), "status")


def test_an_interrupt_in_the_drill_itself_still_stops(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    module = _script()
    binary = _fake(tmp_path)
    original = module._Drill.json_command

    def interrupted(self: object, *words: str, **kwargs: object) -> object:
        if words[0] == "send":
            raise KeyboardInterrupt
        return original(self, *words, **kwargs)

    monkeypatch.setattr(module._Drill, "json_command", interrupted)
    assert module.main(
        ["--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 130
    assert _calls(tmp_path)[-1] == "stop"
    assert not (tmp_path / "root").exists()


@pytest.mark.parametrize("stop", ["empty", "other", "unproved"])
def test_a_stop_that_proved_nothing_keeps_the_root(
        tmp_path: Path, stop: str) -> None:
    # Exit 0 with {} cleaned the root before this, and so did a stop
    # naming another lane with nothing asked and nothing recorded.
    done = _run(tmp_path, "--clean", "--json", scenario={"stop": stop})
    assert done.returncode == 1
    assert "did not stop" in done.stderr
    assert "didn't prove this lane stopped" in done.stderr
    assert (tmp_path / "root" / "registry").exists()


def test_a_pending_cancel_waits_for_its_receipt(tmp_path: Path) -> None:
    # The delivery lock was held, so the tombstone stood and the
    # wrapper's next scan filed the note cancelled.
    done = _run(tmp_path, "--clean", scenario={"cancel": "pending"})
    assert done.returncode == 0, done.stderr
    evidence = json.loads(done.stdout)
    assert evidence["cancel"]["outcome"] == "pending"
    assert evidence["cancelled_receipt"]["body"]["state"] == "cancelled"


def test_an_inflight_cancel_waits_for_its_receipt(tmp_path: Path) -> None:
    # The wrapper had claimed the note when the tombstone landed, so
    # the receipt is the queue reader's in-flight document -- no pane,
    # no deadline, no reason -- before the next scan files it cancelled.
    done = _run(tmp_path, "--clean", scenario={"cancel": "inflight"})
    assert done.returncode == 0, done.stderr
    evidence = json.loads(done.stdout)
    assert evidence["cancel"]["outcome"] == "pending"
    assert evidence["cancelled_receipt"]["body"]["state"] == "cancelled"


def test_a_held_note_isnt_this_drills_lane(tmp_path: Path) -> None:
    # The drill queues no delivery order, so a held receipt can't be
    # waited through as ordinary backlog.
    done = _run(tmp_path, scenario={"cancel": "held"})
    assert done.returncode == 1
    assert "isn't this lane's" in done.stderr
    assert _calls(tmp_path)[-1] == "stop"


@pytest.mark.parametrize("moving", ["moving-cancelled", "moving-error"])
def test_a_receipt_that_moved_between_reads_gets_reread(
        tmp_path: Path, moving: str) -> None:
    # The producer takes no lock and reads the queue twice, so the
    # scan filing the tombstone can land between those reads and
    # leave the queue reader's cancelled document, or no document.
    # The poll reads again and judges the settled slim one.
    done = _run(tmp_path, "--clean", scenario={"cancel": moving})
    assert done.returncode == 0, done.stderr
    evidence = json.loads(done.stdout)
    assert evidence["cancelled_receipt"]["body"] == {
        "message_id": "drill-note-1", "state": "cancelled",
        "resend": "only if still wanted: it was set aside untyped",
        "agent": evidence["lane"], "recipient_agent": evidence["lane"],
        "recipient_token": "sha256:0123456789ab"}


def test_a_persistent_receipt_error_is_named_at_the_deadline(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    module = _script()
    monkeypatch.setattr(module, "CANCEL_TIMEOUT", 0.3)
    monkeypatch.setattr(module, "POLL_SECONDS", 0.05)
    binary = _fake(tmp_path, cancel="error-forever")
    assert module.main(
        ["--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 1
    err = capfd.readouterr().err
    assert "wasn't cancelled within" in err
    assert "queue copy drill-note-1.json vanished" in err
    assert _calls(tmp_path)[-1] == "stop"


def test_a_cancel_that_never_lands_refuses_by_name(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    module = _script()
    monkeypatch.setattr(module, "CANCEL_TIMEOUT", 0.3)
    monkeypatch.setattr(module, "POLL_SECONDS", 0.05)
    binary = _fake(tmp_path, cancel="pending-forever")
    assert module.main(
        ["--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 1
    assert "wasn't cancelled within" in capfd.readouterr().err
    assert _calls(tmp_path)[-1] == "stop"


@pytest.mark.parametrize("status", ["taken-over", "turning-over", "unknown",
                                    "stopped", "unreachable", "123"])
def test_a_null_wrapper_refuses_rather_than_waiting(
        tmp_path: Path, status: str) -> None:
    done = _run(tmp_path, scenario={"status": "null", "agent_status": status})
    assert done.returncode == 1
    assert "no wrapper answering" in done.stderr
    assert _calls(tmp_path)[-1] == "stop"


def test_a_closed_stdout_spends_no_lane(tmp_path: Path) -> None:
    binary = _fake(tmp_path)
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--json", "--agentctl", str(binary),
         "--root", str(tmp_path / "root"), "--model", "live-model",
         "--clean"], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        text=True, timeout=60, preexec_fn=lambda: os.close(1))
    assert done.returncode == 2
    assert "no lane started" in done.stderr
    assert _calls(tmp_path) == [] and not (tmp_path / "root").exists()


def test_a_root_too_deep_for_a_socket_refuses_as_setup(tmp_path: Path) -> None:
    deep = tmp_path / ("d" * 60)
    deep.mkdir()
    done = _run(tmp_path, root=deep / ("r" * 40))
    assert done.returncode == 2
    assert "control socket" in done.stderr and "108" in done.stderr
    assert _calls(tmp_path) == []


def test_a_sigterm_stops_the_lane_and_exits_143(tmp_path: Path) -> None:
    # A coordinator's timeout, sent to the drill this test started
    # once its send is under way: the lane still gets its stop.
    binary = _fake(tmp_path, signal="term")
    child = subprocess.Popen(
        [sys.executable, str(SCRIPT), "--agentctl", str(binary),
         "--root", str(tmp_path / "root"), "--model", "live-model",
         "--clean"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    deadline = time.monotonic() + 30
    while "send" not in _calls(tmp_path):
        assert time.monotonic() < deadline, "the drill never sent"
        time.sleep(0.02)
    child.send_signal(signal.SIGTERM)
    _, stderr = child.communicate(timeout=60)
    assert child.returncode == 143, stderr
    assert "terminated (SIGTERM)" in stderr
    assert _calls(tmp_path)[-1] == "stop"
    assert not (tmp_path / "root").exists()


def test_an_interrupt_in_reporting_keeps_the_failure(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    # A cancel failure and a failed stop, with the signal landing in
    # the first stderr write. Finishing again used to stop a second
    # time and report only the stop; a stop that succeeded then could
    # have cleaned the root behind that report.
    module = _script()
    binary = _fake(tmp_path, cancel="too-late", stop="fail")
    original = module._stderr
    seen = {"n": 0}

    def flaky(text: str) -> None:
        seen["n"] += 1
        if seen["n"] == 1:
            raise KeyboardInterrupt
        original(text)

    monkeypatch.setattr(module, "_stderr", flaky)
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 130
    captured = capfd.readouterr()
    assert "cancel didn't set the queued note aside" in captured.err
    assert "did not stop" in captured.err and "approval bypass" in captured.err
    assert json.loads(captured.out)["exit_code"] == 130
    assert _calls(tmp_path).count("stop") == 1
    assert (tmp_path / "root").exists()


def test_an_interrupt_in_the_evidence_names_the_cleanup(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    module = _script()
    binary = _fake(tmp_path)
    original = module._write

    def flaky(fd: int, text: str) -> object:
        if fd == 1:
            raise KeyboardInterrupt
        return original(fd, text)

    monkeypatch.setattr(module, "_write", flaky)
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 130
    captured = capfd.readouterr()
    assert "the lane stopped and the root went away" in captured.err
    assert captured.out == ""  # the document had already started
    assert _calls(tmp_path).count("stop") == 1
    assert not (tmp_path / "root").exists()


def test_an_interrupt_in_setup_keeps_its_refusal(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    module = _script()
    binary = _fake(tmp_path)
    (tmp_path / "root").mkdir()
    original = module._stderr
    seen = {"n": 0}

    def flaky(text: str) -> None:
        seen["n"] += 1
        if seen["n"] == 1:
            raise KeyboardInterrupt
        original(text)

    monkeypatch.setattr(module, "_stderr", flaky)
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model"]) == 130
    assert "already exists" in capfd.readouterr().err


def test_an_interrupt_creating_the_root_names_or_removes_it(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    module = _script()
    binary = _fake(tmp_path)
    original = os.mkdir
    seen = {"n": 0}

    def flaky(path: object, mode: int = 0o777) -> None:
        seen["n"] += 1
        if seen["n"] == 2:  # the root stands, its subdirectories don't
            raise KeyboardInterrupt
        original(path, mode)  # type: ignore[arg-type]

    monkeypatch.setattr(module.os, "mkdir", flaky)
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 130
    monkeypatch.setattr(module.os, "mkdir", original)
    assert "no lane started and the root went away" in capfd.readouterr().err
    assert not (tmp_path / "root").exists()
    # Before the identity, nothing proved the directory, so it stays named.
    stat_original = os.stat

    def stat_flaky(path: object, **kwargs: object) -> object:
        if str(path) == str(tmp_path / "root"):
            raise KeyboardInterrupt
        return stat_original(path, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(module.os, "stat", stat_flaky)
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 130
    monkeypatch.setattr(module.os, "stat", stat_original)
    assert "recorded no identity" in capfd.readouterr().err
    assert (tmp_path / "root").exists()


def test_a_value_named_json_earns_no_error_document(tmp_path: Path) -> None:
    done = subprocess.run([sys.executable, str(SCRIPT), "--model", "--json"],
                          capture_output=True, text=True, timeout=60)
    assert done.returncode == 2 and done.stdout == ""


def test_a_long_refusal_keeps_both_ends() -> None:
    module = _script()
    text = module._refusal_text(
        "headless-muse-drill: cancel failed; " + "x" * 3000
        + "; its root '/some/root' stays for inspection")
    assert len(text) <= module._MAX_REFUSAL
    assert "cancel failed" in text and "stays for inspection" in text


@pytest.mark.parametrize("raw", [b'{"x": 1e999}', b'{"x": -1e999}',
                                 b'{"x": ' + b"[" * 101 + b"]" * 101 + b"}"])
def test_non_finite_floats_and_deep_nesting_refuse_at_the_parse(raw: bytes) -> None:
    module = _script()
    with pytest.raises(module._DrillError):
        module._parse_json(raw, "status")
    # Brackets inside a string aren't nesting.
    assert module._parse_json(
        b'{"x": "' + b"[" * 500 + b'"}', "status")["x"] == "[" * 500


def test_a_sigterm_in_the_stop_still_exits_143(tmp_path: Path) -> None:
    # The stop child dies on SIGTERM, the drill makes its second
    # attempt and the root goes away -- but it used to call that an
    # interrupt at 130, because cleanup kept only a boolean.
    done = _run(tmp_path, "--json", "--clean", scenario={"signal": "stop-term"})
    assert done.returncode == 143, done.stderr
    assert "terminated (SIGTERM)" in done.stderr
    assert "interrupted;" not in done.stderr
    assert json.loads(done.stdout)["exit_code"] == 143
    assert _calls(tmp_path).count("stop") == 2
    assert not (tmp_path / "root").exists()


@pytest.mark.parametrize("terminated", [True, False])
def test_a_signal_in_the_removal_keeps_its_code(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str], terminated: bool) -> None:
    module = _script()
    binary = _fake(tmp_path)

    original = shutil.rmtree

    def cut_short(path: str | Path, ignore_errors: bool = False) -> None:
        # Only the drill's root: the fixture's own teardown removes
        # the parent through this same function.
        if str(path) != str(tmp_path / "root"):
            original(path, ignore_errors=ignore_errors)
            return
        raise module._Terminated if terminated else KeyboardInterrupt

    monkeypatch.setattr(module.shutil, "rmtree", cut_short)
    code = 143 if terminated else 130
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == code
    captured = capfd.readouterr()
    word = "terminated (SIGTERM)" if terminated else "interrupted"
    assert word in captured.err
    assert json.loads(captured.out)["exit_code"] == code
    # The root may remain, and the report names it rather than
    # claiming a removal nobody finished.
    assert "may remain" in captured.err and str(tmp_path / "root") in captured.err
    assert (tmp_path / "root").exists()
    assert _calls(tmp_path).count("stop") == 1


@pytest.mark.parametrize("where,field", [
    ("queue", "queue_state"), ("wrapper", "approvals_pending"),
    ("doctor", "queue_state"), ("stop", "pane_closed")])
def test_a_boolean_isnt_a_count_anywhere(
        tmp_path: Path, where: str, field: str) -> None:
    # paused=0, ok=1, false and 0.0 queue counts and pane_closed=0
    # used to green the whole drill and clean the root, because the
    # comparison never judged the JSON type. Each position refuses
    # on its own now, and an unproved stop keeps its root.
    done = _run(tmp_path, "--clean", scenario={"types": where})
    assert done.returncode == 1, done.stdout + done.stderr
    assert field in done.stderr
    assert _calls(tmp_path)[-1] == "stop"
    if where == "stop":
        assert (tmp_path / "root").exists()
    else:
        assert not (tmp_path / "root").exists()


def test_mismatches_judge_types_before_values() -> None:
    module = _script()
    body = {"queue": {"pending": False, "inflight": 0.0},
            "sent": [0, True, "x"], "paused": 0, "ok": 1,
            "same": {"n": 0, "a": [False, 1.0, None]}}
    wanted = {"queue": {"pending": 0, "inflight": 0},
              "sent": [False, 1, "x"], "paused": False, "ok": True,
              "same": {"n": 0, "a": [False, 1.0, None]}, "gone": None}
    problems = module._mismatches(body, wanted)
    assert [p.split("=")[0] for p in problems] == [
        "queue", "sent", "paused", "ok", "gone"]
    # An extra key in a nested dictionary is a mismatch too, and a
    # float doesn't stand in for an integer count.
    assert module._mismatches({"q": {"p": 0, "extra": 0}},
                              {"q": {"p": 0}})
    assert module._mismatches({"n": 1.0}, {"n": 1})


def test_a_second_signal_doesnt_rename_the_first(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    # SIGTERM in the stop settles the outcome, then an interrupt
    # lands in the first reporting write. The words and the code
    # stay the first signal's.
    module = _script()
    binary = _fake(tmp_path, signal="stop-term")
    original = module._stderr
    seen = {"n": 0}

    def flaky(text: str) -> None:
        seen["n"] += 1
        if seen["n"] == 1:
            raise KeyboardInterrupt
        original(text)

    monkeypatch.setattr(module, "_stderr", flaky)
    assert module.main(
        ["--json", "--agentctl", str(binary), "--root", str(tmp_path / "root"),
         "--model", "live-model", "--clean"]) == 143
    captured = capfd.readouterr()
    assert "terminated (SIGTERM)" in captured.err
    assert json.loads(captured.out)["exit_code"] == 143
    assert _calls(tmp_path).count("stop") == 2
    assert not (tmp_path / "root").exists()
