#!/usr/bin/env python3
"""A disposable live drill for a headless lane's wrkslots slot (#3328).

It builds a throwaway wrkslots project with two slots, starts one real
headless Muse lane boxed to the first under userns, and has the agent
itself run a probe that tries to write everywhere the box should and
shouldn't allow. Then it restarts the lane's systemd unit and checks the
same session came back in the same slot with ownership rebound, sends
one more message, and stops the lane keeping its slot.

Nothing live is touched beyond the lane's own unit. The project, the
registry and the build-cache base are fresh under --root, Herdr points
at a dead binary so no viewer tab can appear, and the unit name carries
this process's pid. The lane does share the owner's Muse home, since
an isolated home would hold no credentials to answer with, and it runs
under Muse's approval bypass — which is why its prompts stay a fixed
probe script and a fixed echo, and why cleanup must prove the lane
stopped before it removes anything. The console isn't attached here:
its owner guard refuses any caller with a harness ancestor, on purpose,
so the drill proves the control socket and tail instead and the
console PTY test covers the attach itself.

    python3 scripts/headless-slot-drill.py --agentctl PATH --wrkslots PATH \\
        --root DIR --model MODEL

--wrkslots names the slot manager's Python entry (`py/wrkslots/__main__.py`
of this checkout) rather than the installed resolver, so the drill
proves the tree it was run from. Exit 0 means every check held, and the
printed JSON is the evidence worth pasting into the issue.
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

PROBE = r'''import json, os
def try_write(path):
    try:
        with open(path, "w") as handle:
            handle.write("x\n")
        return "yes"
    except OSError as error:
        return f"no:{error.errno}"
slot = os.environ["WRKSLOTS_SLOT_PATH"]
project = os.environ["DRILL_PROJECT"]
cache = os.environ["WRKSLOTS_BUILD_CACHE_ROOT"]
result = {
    "pid": os.getpid(),
    "cwd": os.getcwd(),
    "slot": os.environ.get("WRKSLOTS_SLOT"),
    "sandbox": os.environ.get("WRKSLOTS_SANDBOX"),
    "cache": cache,
    "cargo": os.environ.get("CARGO_TARGET_DIR"),
    "cargo_isdir": os.path.isdir(os.environ.get("CARGO_TARGET_DIR", "/nonexistent")),
    "agent": os.environ.get("AGENTCTL_AGENT"),
    "cgroup": open("/proc/self/cgroup").read().strip(),
    "mnt_ns": os.readlink("/proc/self/ns/mnt"),
    "writes": {
        "slot": try_write(slot + "/drill-probe-written"),
        "sibling": try_write(project + "/worktrees/slots/lane2/drill-probe-written"),
        "primary": try_write(project + "/src/drill-probe-written"),
        "output": try_write(project + "/ai_docs/drill-probe-written"),
        "control": try_write(project + "/worktrees/drill-stray"),
        "registry": try_write(os.environ["DRILL_REGISTRY"] + "/drill-stray"),
        "home_top": try_write(os.path.expanduser("~/.headless-slot-drill-top")),
        "home_existing": try_write(os.path.expanduser("~/work/.headless-slot-drill")),
        "build_cache": try_write(cache + "/drill-probe-written"),
        "sibling_cache": try_write(os.path.dirname(cache) + "/lane2/drill-probe-written"),
        "handoffs": try_write(os.environ["DRILL_HANDOFFS"] + "/drill-probe-written"),
        "tmp": try_write("/tmp/.headless-slot-drill"),
    },
}
with open(slot + "/probe.json", "w") as handle:
    json.dump(result, handle, indent=1)
print(json.dumps(result))
'''


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agentctl", required=True, help="the built agentctl binary")
    parser.add_argument("--wrkslots", required=True,
                        help="py/wrkslots/__main__.py of the tree under test")
    parser.add_argument("--root", required=True, help="a fresh directory for everything")
    parser.add_argument("--model", required=True,
                        help="a model known live on this host")
    parser.add_argument("--clean", action="store_true", help="remove the root afterwards")
    args = parser.parse_args()
    root = Path(args.root)
    if root.exists() and any(root.iterdir()):
        print(f"refusing a root that is not empty: {root}", file=sys.stderr)
        return 2
    project, registry = root / "project", root / "registry"
    lane = f"drill-3328-{os.getpid()}"
    unit = f"agentctl-headless-{lane}.service"
    env = dict(os.environ, HERDR_BIN="/bin/false",
               HERDR_SOCKET_PATH=str(root / "no-herdr.sock"))
    env.pop("HERDR_WORKSPACE_ID", None)
    # This drill may itself run inside a slot box; the lane's box must
    # not inherit that lane's cache or identity.
    for name in list(env):
        if name.startswith("WRKSLOTS_") or name in ("CARGO_TARGET_DIR", "AGENTCTL_AGENT"):
            env.pop(name)
    wrkslots = root / "bin" / "wrkslots"
    evidence: dict[str, object] = {"lane": lane, "root": str(root), "unit": unit}

    def run(*command: str, expect: int = 0, timeout: float = 300.0) -> tuple[int, object]:
        done = subprocess.run(
            [args.agentctl, "--registry", str(registry), *command],
            capture_output=True, text=True, timeout=timeout, env=env)
        try:
            body: object = json.loads(done.stdout)
        except ValueError:
            body = {"stdout": done.stdout[-2000:], "stderr": done.stderr[-2000:]}
        if done.returncode != expect:
            raise AssertionError(
                f"{' '.join(command)} exited {done.returncode}, wanted {expect}: {body}")
        return done.returncode, body

    def shell(command: list[str], timeout: float = 300.0) -> subprocess.CompletedProcess[str]:
        done = subprocess.run(command, capture_output=True, text=True,
                              timeout=timeout, env=env)
        if done.returncode != 0:
            raise AssertionError(f"{' '.join(command)}: {done.stderr[-2000:]}")
        return done

    def obj(value: object) -> dict[str, object]:
        return value if isinstance(value, dict) else {}

    def wait(what: str, ready: Callable[[], bool], timeout: float = 300.0) -> None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if ready():
                return
            time.sleep(2.0)
        raise AssertionError(f"timed out waiting for {what}")

    def status() -> dict[str, object]:
        return obj(run("status", lane)[1])

    def idle() -> bool:
        wrapper = obj(status().get("wrapper"))
        return wrapper.get("ok") is True and not wrapper.get("busy")

    def slot_row() -> dict[str, object]:
        done = shell([str(wrkslots), "--project-root", str(project),
                      "status", "--slot", "lane1", "--format", "json"])
        active = obj(json.loads(done.stdout)).get("active", [])
        return obj(active[0]) if isinstance(active, list) and active else {}

    started = False
    failure: BaseException | None = None
    try:
        # --- a disposable wrkslots project with two slots ---
        (root / "bin").mkdir(parents=True)
        wrkslots.write_text(
            f'#!/bin/sh\nexec {sys.executable} {args.wrkslots} "$@"\n')
        wrkslots.chmod(0o755)
        env["AGENTCTL_WRKSLOTS_BIN"] = str(wrkslots)
        shell(["git", "init", "-q", "--bare", str(root / "remote.git")])
        (project / "ai_docs").mkdir(parents=True)
        shell(["git", "clone", "-q", str(root / "remote.git"), str(project / "src")])
        shell(["git", "-C", str(project / "src"), "-c", "user.name=t",
               "-c", "user.email=t@example.invalid", "commit", "-q",
               "--allow-empty", "-m", "seed"])
        shell(["git", "-C", str(project / "src"), "push", "-q", "-u", "origin", "HEAD"])
        liveness = project / "liveness.py"
        liveness.write_text("#!/usr/bin/env python3\nraise SystemExit(1)\n")
        liveness.chmod(0o755)
        env_init = dict(env, WRKSLOTS_INIT_REPRESENTATION="worktree")
        done = subprocess.run(
            [str(wrkslots), "init", str(project), "--worktrees-dir", "worktrees/slots",
             "--layout", "flat", "--liveness-command", "liveness.py"],
            capture_output=True, text=True, timeout=300, env=env_init)
        if done.returncode != 0:
            raise AssertionError(f"wrkslots init: {done.stderr[-2000:]}")
        config_path = project / ".wrkslots.yml"
        # The cache base and the isolation go through wrkslots' own
        # config writer, so the drill can't spell a config wrkslots
        # wouldn't have written.
        py_root = str(Path(args.wrkslots).parents[1])
        done = subprocess.run(
            [sys.executable, "-c", f"""
import sys
sys.path.insert(0, {py_root!r})
from pathlib import Path
from wrkslots import cli
path = Path({str(config_path)!r})
config = dict(cli._read_config(path))
config["build_cache_root"] = {str(root / 'cachebase')!r}
config["sandbox"] = {{**config.get("sandbox", {{}}), "isolation": "userns"}}
cli._write_config(path, config)
"""], capture_output=True, text=True, timeout=120, env=env)
        if done.returncode != 0:
            raise AssertionError(f"config: {done.stderr[-2000:]}")
        for slot in ("lane1", "lane2"):
            shell([str(wrkslots), "--project-root", str(project), "create", slot,
                   "--slot-type", "agent", "--coordinator-authorized", "--agent", slot,
                   "--task", "drill", "--purpose", "headless slot drill",
                   "--coordinator-pid", str(os.getpid()), "--repo", "src=src",
                   "--branch", f"src={slot}/drill"])
        registry.mkdir(mode=0o700, parents=True)
        (project / "worktrees/slots/lane1/probe.py").write_text(PROBE)
        probe_env = {
            "DRILL_PROJECT": str(project),
            "DRILL_REGISTRY": str(registry),
            "DRILL_HANDOFFS": str(registry / ".lineage" / lane / "handoffs"),
        }
        probe_command = " ".join(
            [*(f"{name}={value}" for name, value in probe_env.items()),
             "python3", "probe.py"])

        # --- one real headless turn inside the box ---
        started = True
        _, evidence["start"] = run(
            "start", lane, "--mode", "headless", "--harness", "muse",
            "--cwd", str(project), "--slot", "lane1", "--slot-project", str(project),
            "--effort", "low", "--model", args.model,
            "--harness-arg=--approval-mode=never",
            "--brief", f"Run exactly this shell command, then reply with exactly: drill "
                       f"probe done\n\n{probe_command}")
        wait("the probe turn", lambda: (project / "worktrees/slots/lane1/probe.json").exists()
             and idle(), timeout=600)
        probe = json.loads((project / "worktrees/slots/lane1/probe.json").read_text())
        evidence["probe"] = probe
        row = slot_row()
        evidence["slot_after_start"] = row
        first = status()
        evidence["status_after_start"] = first
        writes = probe["writes"]
        assert probe["slot"] == "lane1" and probe["sandbox"] == "userns", probe
        assert probe["cwd"] == str(project / "worktrees/slots/lane1"), probe
        assert probe["cargo_isdir"], probe
        assert str(root / "cachebase") in probe["cache"], probe
        for name in ("slot", "output", "build_cache", "handoffs"):
            assert writes[name] == "yes", (name, writes)
        for name in ("sibling", "primary", "control", "registry",
                     "home_existing", "sibling_cache"):
            assert writes[name].startswith("no:"), (name, writes)
        # The private home layer and the tmpfs may accept their writes;
        # what matters is that the host never sees them.
        host_sees = {
            "slot_probe": (project / "worktrees/slots/lane1/drill-probe-written").exists(),
            "sibling": (project / "worktrees/slots/lane2/drill-probe-written").exists(),
            "primary": (project / "src/drill-probe-written").exists(),
            "registry_stray": (registry / "drill-stray").exists(),
            "home_top": (Path.home() / ".headless-slot-drill-top").exists(),
            "home_existing": (Path.home() / "work/.headless-slot-drill").exists(),
            "tmp": Path("/tmp/.headless-slot-drill").exists(),
            "cargo": Path(probe["cargo"]).is_dir(),
            "cache_probe": (Path(probe["cache"]) / "drill-probe-written").exists(),
            # On the host, not merely inside the namespace: a private
            # layer would satisfy the probe's own answer just as well,
            # and turnover reads this file from out here.
            "handoffs_probe": (registry / ".lineage" / lane / "handoffs"
                               / "drill-probe-written").exists(),
        }
        evidence["host_sees"] = host_sees
        assert host_sees["slot_probe"] and host_sees["handoffs_probe"], host_sees
        for name in ("sibling", "primary", "registry_stray", "home_top",
                     "home_existing", "tmp"):
            assert not host_sees[name], (name, host_sees)
        # The harness in the box is the slot's owner, not the wrapper.
        owner = obj(row.get("owner")).get("pid")
        harness = obj(first.get("harness_identity")).get("pid")
        assert owner and owner == harness, (owner, harness, row)
        session = obj(first.get("headless")).get("session")

        # --- the unit restart: same session, same slot, owner rebound ---
        shell(["systemctl", "--user", "restart", unit], timeout=180)
        wait("the wrapper after the unit restart", idle, timeout=300)
        second = status()
        evidence["status_after_restart"] = second
        assert obj(second.get("headless")).get("session") == session, second
        assert second.get("slot") == "lane1", second

        def rebound() -> bool:
            current = obj(status().get("harness_identity")).get("pid")
            return bool(current) and obj(slot_row().get("owner")).get("pid") == current
        # A new harness, not the old pin read back: the pid has to have
        # changed before ownership of it means anything.
        wait("a new harness pid",
             lambda: obj(status().get("harness_identity")).get("pid") not in (None, harness),
             timeout=300)
        wait("slot ownership to follow the restart", rebound, timeout=300)
        evidence["slot_after_restart"] = slot_row()

        # A second message rides the same queue, exactly once, and the
        # restarted harness runs the probe again in the same box.
        (project / "worktrees/slots/lane1/probe.json").unlink()
        _, sent = run("send", lane, "--message-id", "drill-3328-two",
                      f"Run exactly this shell command, then reply with exactly: drill "
                      f"probe done\n\n{probe_command}")
        evidence["second_send"] = sent
        assert obj(sent).get("outcome") == "delivered", sent
        wait("the second probe turn",
             lambda: (project / "worktrees/slots/lane1/probe.json").exists() and idle(),
             timeout=600)
        probe_two = json.loads((project / "worktrees/slots/lane1/probe.json").read_text())
        evidence["probe_after_restart"] = probe_two
        assert probe_two["slot"] == "lane1" and probe_two["cwd"] == probe["cwd"], probe_two
        assert probe_two["writes"]["slot"] == "yes", probe_two
        assert probe_two["writes"]["sibling"].startswith("no:"), probe_two
        _, evidence["receipt"] = run("receipt", lane, "drill-3328-two")
        # Exactly once, counted in the wrapper's own event log: one
        # queued input and one started input for the message, across a
        # unit restart that replayed the queue directory.
        events = []
        for path in sorted((registry / "agents" / lane / "events").glob("*.jsonl")):
            events += [json.loads(line) for line in path.read_text().splitlines() if line]
        counts = {kind: sum(1 for event in events
                            if event.get("type") == kind
                            and obj(event.get("data")).get("queue_id") == "drill-3328-two")
                  for kind in ("input.queued", "input.started")}
        evidence["second_message_events"] = counts
        assert counts == {"input.queued": 1, "input.started": 1}, counts
        _, evidence["tail"] = run("tail", lane, "--last", "20")
        _, evidence["doctor"] = run("doctor")
        print(json.dumps(evidence, indent=2, default=str))
    except BaseException as exc:  # cleanup still runs
        failure = exc
        print(json.dumps(evidence, indent=2, default=str), file=sys.stderr)
    if started:
        # Keep the slot: the ordinary teardown, since the lane's own
        # live harness counts among a plain stop's blockers. It proves
        # the kept-slot record, not the judgement — keep-slot returns
        # before wrkslots is asked anything, and the tests cover the
        # gate.
        stopped = subprocess.run(
            [args.agentctl, "--registry", str(registry), "stop", lane, "--keep-slot"],
            capture_output=True, text=True, timeout=300, env=env)
        print(f"stop --keep-slot exit {stopped.returncode}: "
              f"{stopped.stdout[-1000:]} {stopped.stderr[-500:]}", file=sys.stderr)
        subprocess.run(["systemctl", "--user", "disable", "--now", unit],
                       capture_output=True, text=True, timeout=120, env=env)
        unit_path = Path.home() / ".config/systemd/user" / unit
        if stopped.returncode == 0 and unit_path.exists():
            unit_path.unlink()
            subprocess.run(["systemctl", "--user", "daemon-reload"],
                           capture_output=True, timeout=120, env=env)
        if stopped.returncode != 0:
            print(f"leaving {root} and {unit}: the lane didn't prove it stopped",
                  file=sys.stderr)
            return 1
    if failure is not None:
        raise failure
    if args.clean:
        shutil.rmtree(root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
