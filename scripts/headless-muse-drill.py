#!/usr/bin/env python3
"""A disposable live drill for headless Muse (#3091 headless-muse-honesty).

It starts one throwaway Muse lane in a registry of its own, proves
the lane can work in its workspace, restarts the wrapper against the
same record and proves the resumed session can still work there
(#3154 headless-muse-workspace-roots), then echoes, interrupts a
genuinely busy turn that has another input queued behind it, checks
the receipts and doctor, and stops the lane. The registry and
working directory are fresh under --root, Herdr points at a dead binary
so no viewer tab can appear in anyone's terminal, and the wrapper is
detached rather than a systemd unit. The lane does share the owner's
Muse home, settings and MCP servers, because an isolated home would
have no credentials to echo with, and it runs under Muse's approval
bypass in its throwaway directory -- which is why its prompts stay a
fixed echo, a fixed `pwd; cat sentinel.txt` and a fixed sleep, and
why cleanup below must prove the lane stopped before it removes
anything.

The workspace legs exist because an idle wrapper that can't admit a
turn answers status just as cheerfully as one that can. Each leg
therefore waits for its own `input.started` under a watchdog (three
refusals, a filed refusal, or 30 seconds ends the drill with the
harness's own error in the message), and it passes only on a shell
call whose output is the throwaway directory and a sentinel the
prompt never named, one delivery attempt, a successful
`turn.completed`, and a `turn_submit` in Muse's own journal. What
this doesn't prove is the repair of a session opened before roots
travelled: the resumed leg here resumes a session this drill opened
with roots, and a pre-fix session has no workspace and no history
worth the risk of keeping.

Run it gate-free, with a built binary and a model known live on
the host. The harness default is not enough: a live run found the
default model dead while an explicit current model echoed at once,
so --model is required rather than guessed here:

    python3 scripts/headless-muse-drill.py --agentctl PATH --root DIR --model MODEL

Exit 0 means every check held; the printed JSON is the evidence worth
pasting into the issue. The root stays for inspection unless --clean.
"""

import argparse
import json
import os
import secrets
import shutil
import signal
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agentctl", required=True, help="the built agentctl binary")
    parser.add_argument("--root", required=True, help="a fresh directory for the registry")
    parser.add_argument("--model", required=True,
                        help="a model known live on this host; the harness "
                             "default may be dead")
    parser.add_argument("--clean", action="store_true", help="remove the root afterwards")
    args = parser.parse_args()
    root = Path(args.root)
    if root.exists() and any(root.iterdir()):
        print(f"refusing a root that is not empty: {root}", file=sys.stderr)
        return 2
    registry, cwd = root / "registry", root / "cwd"
    cwd.mkdir(parents=True)
    registry.mkdir(mode=0o700)
    # The sentinel's contents never appear in a prompt, so a turn
    # that prints them read the file. Resolved, because the wrapper
    # sends canonical roots and the host reports what it was given.
    sentinel = f"drill-sentinel-{secrets.token_hex(12)}"
    (cwd / "sentinel.txt").write_text(sentinel + "\n")
    cwd = cwd.resolve()
    lane = f"drill-3091-{os.getpid()}"
    env = dict(os.environ, HERDR_BIN="/bin/false",
               HERDR_SOCKET_PATH=str(root / "no-herdr.sock"))
    env.pop("HERDR_WORKSPACE_ID", None)
    evidence: dict[str, object] = {"lane": lane, "root": str(root)}

    def run(*command: str, expect: int = 0, timeout: float = 180.0) -> tuple[int, object]:
        done = subprocess.run(
            [args.agentctl, "--registry", str(registry), *command],
            capture_output=True, text=True, timeout=timeout, env=env)
        try:
            body = json.loads(done.stdout)
        except ValueError:
            body = {"stdout": done.stdout[-2000:], "stderr": done.stderr[-2000:]}
        if done.returncode != expect:
            raise AssertionError(
                f"{' '.join(command)} exited {done.returncode}, wanted {expect}: {body}")
        return done.returncode, body

    def wait(what: str, ready: Callable[[object], bool], timeout: float = 180.0) -> object:
        deadline = time.time() + timeout
        last: object = None
        while time.time() < deadline:
            _, last = run("status", lane)
            if ready(last):
                return last
            time.sleep(1.0)
        raise AssertionError(f"timed out waiting for {what}; last status: {last}")

    def obj(value: object) -> dict[str, object]:
        return value if isinstance(value, dict) else {}

    def wrapper(status: object) -> dict[str, object]:
        return obj(obj(status).get("wrapper"))

    def events() -> list[dict[str, object]]:
        done = subprocess.run(
            [args.agentctl, "--registry", str(registry), "tail", lane,
             "--json", "--since", "0"],
            capture_output=True, text=True, timeout=60.0, env=env)
        if done.returncode != 0:
            raise AssertionError(
                f"tail exited {done.returncode}: {done.stdout[-500:]} {done.stderr[-500:]}")
        found: list[dict[str, object]] = []
        for line in done.stdout.splitlines():
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if isinstance(event, dict) and "type" in event:
                found.append(event)
        return found

    def data(event: dict[str, object]) -> dict[str, object]:
        return obj(event.get("data"))

    def seq(event: dict[str, object]) -> int:
        value = event.get("seq")
        return value if isinstance(value, int) else 0

    def wait_events(what: str, ready: Callable[[list[dict[str, object]]], bool],
                    timeout: float = 180.0) -> list[dict[str, object]]:
        deadline = time.time() + timeout
        last: list[dict[str, object]] = []
        while time.time() < deadline:
            last = events()
            if ready(last):
                return last
            time.sleep(0.5)
        tail = [(event.get("type"), event.get("data")) for event in last[-12:]]
        raise AssertionError(f"timed out waiting for {what}; last events: {tail}")

    def journal(session: str) -> Path:
        # Where the adapter itself looks: MUSE_HOME, else the XDG
        # data home, then sessions/YYYY/MM/DD/<id>/session.jsonl.
        # Exactly one, because a session under several days proves
        # nothing and readdir order must not pick the proof.
        if os.environ.get("MUSE_HOME"):
            home = Path(os.environ["MUSE_HOME"])
        elif os.environ.get("XDG_DATA_HOME"):
            home = Path(os.environ["XDG_DATA_HOME"]) / "muse"
        else:
            home = Path.home() / ".local" / "share" / "muse"
        found = sorted((home / "sessions").glob(f"*/*/*/{session}/session.jsonl"))
        assert len(found) == 1, f"journal for {session}: {found}"
        return found[0]

    def turn_submits(path: Path, marker: str) -> int:
        count = 0
        for line in path.read_text(errors="replace").splitlines():
            try:
                record = json.loads(line)
            except ValueError:
                continue
            command = obj(obj(obj(record).get("payload")).get("record")).get("command")
            prompt = obj(command).get("prompt")
            if obj(command).get("kind") == "turn_submit" and isinstance(prompt, str) \
                    and marker in prompt:
                count += 1
        return count

    def workspace_leg(label: str, message_id: str, session: str,
                      since: int) -> dict[str, object]:
        """One real turn that works in the workspace, or a named failure."""
        # The harness event of this wrapper generation, not an
        # earlier one: `since` is the log's end before it started.
        log = wait_events(
            f"the {label} harness",
            lambda log: any(event.get("type") == "lifecycle.harness"
                            and seq(event) > since for event in log))
        ready = [event for event in log
                 if event.get("type") == "lifecycle.harness" and seq(event) > since][-1]
        assert data(ready).get("workspace_root") == str(cwd), (
            f"the {label} harness reported workspace "
            f"{data(ready).get('workspace_root')!r}, wanted {cwd}: {ready}")
        before = max((seq(event) for event in log), default=0)
        marker = f"drill-workspace-{label}"
        _, sent = run(
            "send", lane, "--queue-only", "--message-id", message_id,
            f"{marker}: Run exactly one shell command, `pwd; cat sentinel.txt`, "
            "and then reply with exactly its two output lines and nothing else.")
        # The watchdog. A refusal the wrapper filed, three refusals,
        # or 30 seconds without the model starting the input all end
        # the drill here, with the harness's own error in the
        # message -- the failure this leg exists to catch ran for
        # three minutes and left no reason anywhere (#3154).
        deadline = time.time() + 30.0
        while True:
            log = events()
            mine = [event for event in log if seq(event) > before
                    and data(event).get("queue_id") == message_id]
            refusals = [event for event in mine if event.get("type") == "input.refused"]
            if any(data(event).get("disposition") == "failed" for event in refusals) \
                    or len(refusals) >= 3:
                raise AssertionError(
                    f"the {label} turn was refused: "
                    f"{[data(event) for event in refusals]}")
            if any(event.get("type") == "input.started" for event in mine):
                break
            if time.time() >= deadline:
                raise AssertionError(
                    f"the {label} turn hadn't started within 30 s; "
                    f"its events: {[(event.get('type'), data(event)) for event in mine]}")
            time.sleep(0.5)
        log = wait_events(
            f"the {label} turn to complete",
            lambda log: any(event.get("type") == "turn.completed"
                            and event.get("causation") == message_id
                            and seq(event) > before for event in log))
        leg = [event for event in log if seq(event) > before]
        mine = [event for event in leg if data(event).get("queue_id") == message_id]
        kinds = [event.get("type") for event in mine]
        assert kinds.count("input.queued") == 1, mine
        assert kinds.count("input.started") == 1, mine
        assert "input.refused" not in kinds, mine
        completed = [event for event in leg if event.get("type") == "turn.completed"
                     and event.get("causation") == message_id]
        assert len(completed) == 1 and data(completed[0]).get("outcome") == "completed", \
            completed
        # A shell call that really ran there: its output names the
        # throwaway directory and a sentinel no prompt carried.
        assert any(event.get("type") == "tool.started" for event in leg), leg
        outputs = []
        for event in leg:
            if event.get("type") != "tool.completed":
                continue
            preview = data(event).get("preview")
            if isinstance(preview, list):
                outputs.append("\n".join(str(line) for line in preview))
        assert any(str(cwd) in output and sentinel in output for output in outputs), (
            f"no tool output proved the {label} workspace: {outputs}")
        _, receipt = run("receipt", lane, message_id)
        assert obj(receipt).get("state") == "delivered", receipt
        assert obj(receipt).get("delivery_attempts") == 1, receipt
        path = journal(session)
        submits = turn_submits(path, marker)
        assert submits == 1, f"{submits} turn_submit records for {marker} in {path}"
        return {
            "harness": ready,
            "send": sent,
            "events": leg,
            "receipt": receipt,
            "journal": str(path),
            "turn_submits": submits,
        }

    def restart_wrapper(session: str) -> tuple[int, subprocess.Popen[str]]:
        """End the wrapper cleanly and run it again on the same record.

        `agentctl stop` would archive the record and `restart` is for
        a pane, so this is the documented supervisor move: SIGTERM
        closes the harness's input and the wrapper exits 0, then
        `run-headless` opens the recorded session again. The pid is
        proved from its own command line before anything is signalled.
        """
        _, status = run("status", lane)
        pid = wrapper(status).get("wrapper_pid")
        assert isinstance(pid, int) and pid > 0, status
        cmdline = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        words = [word.decode(errors="replace") for word in cmdline if word]
        assert "run-headless" in words and lane in words \
            and str(registry) in words, words
        before = max((seq(event) for event in events()), default=0)
        os.kill(pid, signal.SIGTERM)
        socket = registry / "agents" / lane / "control.sock"
        deadline = time.time() + 90.0
        while time.time() < deadline and (Path(f"/proc/{pid}").exists()
                                          or socket.exists()):
            time.sleep(0.5)
        assert not Path(f"/proc/{pid}").exists() and not socket.exists(), (
            f"the wrapper (pid {pid}) didn't end on SIGTERM")
        log = (root / "wrapper-restart.log").open("a")
        process = subprocess.Popen(
            [args.agentctl, "--registry", str(registry), "run-headless", lane],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            start_new_session=True, env=env, text=True)
        # A new wrapper on the old session, and the spawn event says
        # it resumed rather than starting over.
        status = wait("the restarted wrapper",
                      lambda status: wrapper(status).get("ok") is True
                      and wrapper(status).get("wrapper_pid") not in (None, pid))
        assert obj(status).get("session") == session, status
        log_events = wait_events(
            "the resumed harness spawn",
            lambda log: any(event.get("type") == "lifecycle.harness_spawned"
                            and seq(event) > before for event in log))
        spawned = [event for event in log_events
                   if event.get("type") == "lifecycle.harness_spawned"
                   and seq(event) > before][-1]
        assert data(spawned).get("resume") is True, spawned
        return before, process

    # Set before start runs: a start that registered the lane and then
    # failed must not leave an approval-bypassing wrapper behind.
    started = False
    restarted: subprocess.Popen[str] | None = None
    failure: BaseException | None = None
    stopped: subprocess.CompletedProcess[str] | None = None
    try:
        # A throwaway lane declares its own launch, never an owner
        # profile: start refuses an undeclared effort (#1216), and
        # the drill's `sleep 45` needs Muse's permission bypass,
        # --approval-mode=never, which serve reads as allowAll and
        # which leaves the sandbox on, unlike --yolo. serve_launch
        # already adds --trust-workspace and
        # --disable-request-user-input, so nothing else is needed.
        command = ["start", lane, "--mode", "headless", "--harness", "muse",
                   "--cwd", str(cwd), "--detached", "--effort", "low",
                   "--harness-arg=--approval-mode=never"]
        command += ["--model", args.model]
        started = True
        _, evidence["start"] = run(*command, timeout=300.0)
        wait("the wrapper", lambda status: wrapper(status).get("ok") is True)
        _, doctor = run("doctor")
        evidence["doctor_fresh"] = doctor
        rows = doctor.get("records", []) if isinstance(doctor, dict) else []
        assert rows and rows[0].get("findings") == [], f"a fresh lane is not clean: {rows}"

        # The workspace, fresh and then resumed (#3154). Doctor
        # calling the lane clean proves nothing here: the lane that
        # drew 93 refusals was clean and idle throughout, because no
        # check had asked it to do any work. Each leg asks.
        _, status = run("status", lane)
        session = obj(status).get("session")
        assert isinstance(session, str) and session, status
        evidence["session"] = session
        evidence["workspace_fresh"] = workspace_leg(
            "fresh", "drill-workspace-1", session, since=0)
        since, restarted = restart_wrapper(session)
        evidence["workspace_resumed"] = workspace_leg(
            "resumed", "drill-workspace-2", session, since=since)

        # Echo, and the receipt must earn its delivered.
        _, sent = run("send", lane, "--message-id", "drill-echo-1",
                      "Reply with exactly: drill echo ok")
        evidence["echo_send"] = sent
        assert obj(sent).get("outcome") == "delivered", sent
        wait("the echo turn", lambda status: not wrapper(status).get("busy"))
        _, evidence["echo_receipt"] = run("receipt", lane, "drill-echo-1")

        # A busy turn with another input queued behind it is the case
        # the old interrupt got wrong: it named the queued input.
        _, slow = run("send", lane, "--message-id", "drill-slow-1",
                      "Run the shell command `sleep 45`, then reply: drill slow done")
        evidence["slow_send"] = slow
        status = wait("a named running turn",
                      lambda status: bool(wrapper(status).get("running_turn")))
        running = wrapper(status)["running_turn"]
        _, queued = run("send", lane, "--queue-only", "--message-id", "drill-note-1",
                        "A note queued behind the slow turn.")
        evidence["queued_send"] = queued
        assert obj(queued).get("outcome") == "pending", queued
        _, evidence["cancel"] = run("cancel", lane, "drill-note-1",
                                    "--reason", "drill receipt check")
        code, receipt = run("receipt", lane, "drill-note-1", expect=65)
        evidence["cancelled_receipt"] = {"exit": code, "body": receipt}

        _, body = run("interrupt", lane)
        answer = body.get("answer", {}) if isinstance(body, dict) else {}
        evidence["interrupt"] = body
        assert answer.get("ok") is True, answer
        assert answer.get("turn_id") == running, (answer, running)
        status = wait("idle after the interrupt",
                      lambda status: not wrapper(status).get("busy"))
        evidence["status_after_interrupt"] = status
        # No turn running now: a refusal, and no 30 s hold. The
        # wrapper refusal reaches the CLI as a delivery error, exit
        # 75, not 1 (proved by a live run).
        code, refused = run("interrupt", lane, expect=75)
        assert "no turn is running" in json.dumps(refused), refused
        evidence["idle_interrupt"] = {"exit": code, "body": refused}

        _, evidence["tail"] = run("tail", lane, "--last", "40")
        _, doctor = run("doctor", expect=0)
        evidence["doctor_after"] = doctor
        print(json.dumps(evidence, indent=2, default=str))
    except BaseException as exc:  # cleanup still runs, then this rises again
        failure = exc
    if started:
        stopped = subprocess.run(
            [args.agentctl, "--registry", str(registry), "stop", lane],
            capture_output=True, text=True, timeout=180.0, env=env)
        if stopped.returncode != 0:
            # The root stays: it holds the record and socket of a lane
            # that may still be running under the approval bypass.
            print(f"the drill lane {lane} did not stop (exit "
                  f"{stopped.returncode}); its root {root} stays for "
                  f"inspection: {stopped.stdout[-500:]} {stopped.stderr[-500:]}",
                  file=sys.stderr)
            if failure is None:
                return 1
        elif restarted is not None:
            # The stop proved the wrapper gone; reap the one this
            # drill launched itself rather than leaving a zombie.
            restarted.wait(timeout=30.0)
    if args.clean and (stopped is None or stopped.returncode == 0):
        shutil.rmtree(root, ignore_errors=True)
    if failure is not None:
        raise failure
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
