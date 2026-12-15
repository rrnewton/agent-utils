#!/usr/bin/env python3
"""A disposable live drill for headless Muse (#3091 headless-muse-honesty).

It starts one throwaway Muse lane in a registry of its own, echoes,
interrupts a genuinely busy turn that has another input queued behind
it, checks the receipts and doctor, and stops the lane. The registry and
working directory are fresh under --root, Herdr points at a dead binary
so no viewer tab can appear in anyone's terminal, and the wrapper is
detached rather than a systemd unit. The lane does share the owner's
Muse home, settings and MCP servers, because an isolated home would
have no credentials to echo with, and it runs under Muse's approval
bypass in its throwaway directory -- which is why its prompts stay a
fixed echo and a fixed sleep, and why cleanup below must prove the
lane stopped before it removes anything.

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
import shutil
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

    # Set before start runs: a start that registered the lane and then
    # failed must not leave an approval-bypassing wrapper behind.
    started = False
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
    if args.clean and (stopped is None or stopped.returncode == 0):
        shutil.rmtree(root, ignore_errors=True)
    if failure is not None:
        raise failure
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
