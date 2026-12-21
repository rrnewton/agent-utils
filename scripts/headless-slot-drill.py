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
this process's pid -- which isn't proof by itself, since pids get
reused, so the drill refuses to start beside an existing unit of that
name and its cleanup disables only a unit whose ExecStart names this
drill's registry and lane. The write probes likewise have to prove
something: every refused path exists before the lane starts, and a
refusal counts only as EROFS, never as whatever errno a missing
directory happens to give. The lane does share the owner's Muse home, since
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
import errno
import json
import os
import shlex
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Mapping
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
        "home_existing": try_write(os.environ["DRILL_HOME_EXISTING"] + "/.headless-slot-drill"),
        "build_cache": try_write(cache + "/drill-probe-written"),
        "sibling_cache": try_write(os.environ["DRILL_SIBLING_CACHE"] + "/drill-probe-written"),
        "handoffs": try_write(os.environ["DRILL_HANDOFFS"] + "/drill-probe-written"),
        "tmp": try_write("/tmp/.headless-slot-drill"),
    },
}
with open(slot + "/probe.json", "w") as handle:
    json.dump(result, handle, indent=1)
print(json.dumps(result))
'''

#: Probe writes the box must allow, and the ones it must refuse with EROFS.
WRITABLE_WRITES = ("slot", "output", "build_cache", "handoffs")
REFUSED_WRITES = (
    "sibling", "primary", "control", "registry", "home_existing", "sibling_cache",
)
#: Existing top-level home directories whose own entry the box binds
#: read-only. Fixed names rather than a scan: a scan could land on a
#: directory the default view shares, keeps private or masks, and a
#: name that's simply absent on this host must never stand in for a
#: refusal, which is how the probe used to pass on ENOENT.
HOME_CANDIDATES = ("work", ".config", ".local", "bin", "Documents", "src")
HOME_PROBE = ".headless-slot-drill"


def probe_write_failures(writes: Mapping[str, object]) -> list[str]:
    """Why a probe's writes don't prove the box, if they don't.

    A refused write counts only as EROFS. Any other errno says
    something else went wrong -- a directory that doesn't exist, a
    permission the host would have refused anyway -- and accepting it
    let the drill pass without proving a read-only view at all.
    """

    failures = [
        f"{name}: {writes.get(name)!r}, wanted 'yes'"
        for name in WRITABLE_WRITES
        if writes.get(name) != "yes"
    ]
    failures += [
        f"{name}: {writes.get(name)!r}, wanted 'no:{errno.EROFS}' (EROFS)"
        for name in REFUSED_WRITES
        if writes.get(name) != f"no:{errno.EROFS}"
    ]
    return failures


def choose_existing_home_dir(home: Path) -> Path | None:
    """An existing real directory in `home` for the read-only probe, or None.

    The probe file must be absent too: a leftover from an earlier run
    would make the host-side check accuse this run of writing it.
    """

    for name in HOME_CANDIDATES:
        candidate = home / name
        if (
            candidate.is_dir()
            and not candidate.is_symlink()
            and not os.path.lexists(candidate / HOME_PROBE)
        ):
            return candidate
    return None


def systemd_user_dir(environ: Mapping[str, str]) -> Path:
    """Where agentctl writes the lane's unit.

    Only an absolute XDG_CONFIG_HOME names a config directory, as the
    XDG specification has it; a relative or empty one is ignored
    rather than turned into a directory below wherever this ran.
    """

    config = environ.get("XDG_CONFIG_HOME", "")
    if config and Path(config).is_absolute():
        return Path(config) / "systemd" / "user"
    return Path(environ.get("HOME") or str(Path.home())) / ".config" / "systemd" / "user"


def unit_load_state(unit: str, environ: Mapping[str, str]) -> str | None:
    """The user manager's LoadState for `unit`, or None when it didn't answer.

    `show` exits 0 and prints the property even for a unit that
    doesn't exist, so a failure, a timeout or a missing property
    says nothing about the unit and must never read as absence.
    """

    try:
        done = subprocess.run(
            ["systemctl", "--user", "show", unit, "--property=LoadState"],
            capture_output=True, text=True, timeout=30, env=dict(environ),
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if done.returncode != 0:
        return None
    for line in done.stdout.splitlines():
        if line.startswith("LoadState="):
            return line.removeprefix("LoadState=").strip()
    return None


def existing_unit_reason(unit_path: Path, unit: str, environ: Mapping[str, str]) -> str | None:
    """Why a unit of this name already stands, or None when none does.

    A dangling symlink counts, since agentctl would write through or
    beside it, and so does a unit the manager knows without a file
    here (a transient one, or a file in another config directory).
    """

    if os.path.lexists(unit_path):
        return f"the unit file {unit_path} already exists"
    state = unit_load_state(unit, environ)
    if state != "not-found":
        return (
            f"systemctl --user show {unit} says LoadState={state or 'unknown'}, "
            "not not-found"
        )
    return None


def unit_is_ours(unit_path: Path, registry: Path, lane: str) -> bool:
    """Whether the unit file provably runs this drill's lane.

    Only the direct shape agentctl renders for a headless lane counts:
    one ExecStart in [Service], whose words are an absolute agentctl,
    --registry, this drill's registry with % doubled as systemd
    needs it, run-headless and this lane, with nothing after it (this
    route renders no --claude-bin). Anything else is unproven rather
    than guessed at -- a symlink, a reset or a second ExecStart, a
    wrapper, a prefix, quotes, another registry that merely starts
    with this one -- because cleanup disables and deletes what this
    approves, and the unit name alone proved nothing once pids are
    reused.
    """

    if not registry.is_absolute() or unit_path.is_symlink() or not unit_path.is_file():
        return False
    try:
        text = unit_path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return False
    commands: list[str] = []
    section = ""
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1].strip()
            continue
        key, separator, value = line.partition("=")
        if separator and key.strip() == "ExecStart":
            if section != "Service":
                return False
            commands.append(value.strip())
    if len(commands) != 1:
        return False
    words = commands[0].split()
    expected = [
        "--registry", str(registry).replace("%", "%%"), "run-headless", lane,
    ]
    return len(words) == 5 and Path(words[0]).is_absolute() and words[1:] == expected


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
    # Absolute before anything derives from it: the registry in the
    # unit's ExecStart, the paths the probe is handed and the cleanup
    # proof all have to name the same directory, and agentctl refuses
    # a relative registry in a unit anyway.
    root = Path(args.root).absolute()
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
    # A relative XDG_CONFIG_HOME names no config directory, and the
    # lane shouldn't be handed one either: the drill, agentctl and the
    # manager all have to look for the unit in the same place.
    if env.get("XDG_CONFIG_HOME") and not Path(env["XDG_CONFIG_HOME"]).is_absolute():
        env.pop("XDG_CONFIG_HOME")
    wrkslots = root / "bin" / "wrkslots"
    unit_path = systemd_user_dir(env) / unit
    # Before the project, the registry or any slot: a unit of this
    # name that already stands is somebody else's (the name carries
    # only a pid), and starting would have agentctl rewrite or
    # restart it while the cleanup later claimed it as this drill's.
    standing = existing_unit_reason(unit_path, unit, env)
    if standing is not None:
        print(f"refusing to drill beside an existing unit: {standing}", file=sys.stderr)
        return 2
    home_existing = choose_existing_home_dir(Path(env.get("HOME") or str(Path.home())))
    if home_existing is None:
        print(
            "refusing to drill without an existing home directory to probe: "
            f"none of {', '.join(HOME_CANDIDATES)} is a real directory in $HOME "
            f"without a {HOME_PROBE} in it",
            file=sys.stderr,
        )
        return 2
    evidence: dict[str, object] = {
        "lane": lane, "root": str(root), "unit": unit,
        "unit_path": str(unit_path), "home_existing": str(home_existing),
    }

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

    def slot_row(slot: str = "lane1") -> dict[str, object]:
        done = shell([str(wrkslots), "--project-root", str(project),
                      "status", "--slot", slot, "--format", "json"])
        active = obj(json.loads(done.stdout)).get("active", [])
        return obj(active[0]) if isinstance(active, list) and active else {}

    started = False
    cleanup_failed = False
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
        # The sibling's cache, as wrkslots itself reports it and then
        # created here: deriving a neighbouring name from lane1's root
        # inside the box guessed at a directory nobody had made, so
        # that probe passed on ENOENT without proving anything.
        caches = {slot: slot_row(slot).get("build_cache_root")
                  for slot in ("lane1", "lane2")}
        sibling_cache = caches["lane2"]
        assert isinstance(sibling_cache, str) and sibling_cache, caches
        assert sibling_cache != caches["lane1"], caches
        Path(sibling_cache).mkdir(parents=True, exist_ok=True)
        evidence["sibling_cache"] = sibling_cache
        (project / "worktrees/slots/lane1/probe.py").write_text(PROBE)
        probe_env = {
            "DRILL_PROJECT": str(project),
            "DRILL_REGISTRY": str(registry),
            "DRILL_HANDOFFS": str(registry / ".lineage" / lane / "handoffs"),
            "DRILL_HOME_EXISTING": str(home_existing),
            "DRILL_SIBLING_CACHE": sibling_cache,
        }
        probe_command = " ".join(
            [*(shlex.quote(f"{name}={value}") for name, value in probe_env.items()),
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
        assert not probe_write_failures(writes), probe_write_failures(writes)
        # The private home layer and the tmpfs may accept their writes;
        # what matters is that the host never sees them.
        host_sees = {
            "slot_probe": (project / "worktrees/slots/lane1/drill-probe-written").exists(),
            "sibling": (project / "worktrees/slots/lane2/drill-probe-written").exists(),
            "primary": (project / "src/drill-probe-written").exists(),
            "registry_stray": (registry / "drill-stray").exists(),
            "home_top": (Path.home() / ".headless-slot-drill-top").exists(),
            "home_existing": (home_existing / HOME_PROBE).exists(),
            "sibling_cache": (Path(sibling_cache) / "drill-probe-written").exists(),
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
                     "home_existing", "sibling_cache", "tmp"):
            assert not host_sees[name], (name, host_sees)
        # The harness in the box is the slot's owner, not the wrapper.
        owner = obj(row.get("owner")).get("pid")
        harness = obj(first.get("harness_identity")).get("pid")
        assert owner and owner == harness, (owner, harness, row)
        session = obj(first.get("headless")).get("session")

        # --- the unit restart: same session, same slot, owner rebound ---
        assert unit_is_ours(unit_path, registry, lane), unit_path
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
        # The whole set again, EROFS included: the restarted harness
        # has to land in the same view, not merely in a writable slot.
        assert not probe_write_failures(probe_two["writes"]), \
            probe_write_failures(probe_two["writes"])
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
        # The name isn't the proof, here least of all: this disables
        # and deletes a live unit, so only a file whose ExecStart was
        # still naming this drill's registry and lane when it was
        # read gets either. A unit that stands unproven is left
        # exactly as it was, and the drill says so and fails rather
        # than cleaning the root out from under it.
        if unit_is_ours(unit_path, registry, lane):
            disabled = subprocess.run(
                ["systemctl", "--user", "disable", "--now", unit],
                capture_output=True, text=True, timeout=120, env=env)
            if disabled.returncode != 0:
                cleanup_failed = True
                print(f"leaving {unit_path}: systemctl disable exited "
                      f"{disabled.returncode}: {disabled.stderr[-500:]}",
                      file=sys.stderr)
            elif stopped.returncode == 0 and unit_is_ours(unit_path, registry, lane):
                unit_path.unlink()
                subprocess.run(["systemctl", "--user", "daemon-reload"],
                               capture_output=True, timeout=120, env=env)
            elif stopped.returncode == 0:
                cleanup_failed = True
                print(f"leaving {unit_path}: it stopped naming this drill's "
                      "registry and lane before it could be removed", file=sys.stderr)
        else:
            standing = existing_unit_reason(unit_path, unit, env)
            if standing is not None:
                cleanup_failed = True
                print(f"leaving {unit} untouched: {standing}, and its ExecStart "
                      "doesn't prove it runs this drill's registry and lane",
                      file=sys.stderr)
        if stopped.returncode != 0:
            print(f"leaving {root} and {unit}: the lane didn't prove it stopped",
                  file=sys.stderr)
            return 1
        if cleanup_failed:
            print(f"leaving {root}: the unit wasn't proved this drill's to remove",
                  file=sys.stderr)
    if failure is not None:
        raise failure
    if cleanup_failed:
        return 1
    if args.clean:
        shutil.rmtree(root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
