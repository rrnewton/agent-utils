#!/usr/bin/env python3
"""Run one Cargo leg in a throwaway farmd farm, on the pinned versions.

This is the driver behind the disposable route, checked in as it runs
rather than as anyone remembered it. It mints throwaway identities into
one tree, starts the pinned farmd serving on loopback with one
ungoverned worker, submits one exact committed bundle to a profile
whose argv comes from the operator instead of the bundle, collects the
declared outputs, and stops the farm. The standing server never learns
the disposable one exists, which is the point: no grant, no profile and
no whole-farm upgrade stands between a lane and a spare box.

    run_leg.py NAME BUNDLE COMMIT TREE -- PACKAGE FILTER [...]
    run_leg.py --runner /usr/local/bin/cargo-clippy-focused \\
        NAME BUNDLE COMMIT TREE -- -p PACKAGE

Everything the leg runs comes from ``pins.json`` beside this file, and
the driver refuses a farmd binary that doesn't report the pinned
version and commit before it creates anything. The image is named by
exact digest and served from a Podman store the operator seeded
(``--store``), so no pull, registry credential or network is involved.

Its limits belong on the receipt. An ungoverned container has no hard
disk quota, so the declared disk is an admission figure rather than a
cap. Submodule contents aren't fetched, container-shaped legs skip or
fail honestly where they want a real user session or two filesystems,
and timing means little on a box that isn't exclusive. A disposable
green is focused evidence with its assumptions attached; it isn't gate
credit. A leg whose outputs were collected disposes of its farm state,
tokens included, and keeps the submit and wait records beside the
outputs; a leg that couldn't be collected keeps the state, since that's
the diagnosis. ``farm_reaper.py`` owns the other shape, the whole-tree
validate folders.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import cast

HERE = Path(__file__).resolve().parent


def load_pins(path: Path) -> dict[str, object]:
    pins = cast("dict[str, object]", json.loads(path.read_text()))
    for key in ("farmd", "image", "leg", "worker"):
        if key not in pins:
            raise SystemExit(f"{path}: no {key!r} pin")
    image = str(pins["image"])
    if "@sha256:" not in image or len(image.rsplit(":", 1)[1]) != 64:
        raise SystemExit(f"{path}: image {image!r} is not pinned by digest")
    return pins


def check_farmd(binary: str, pins: dict[str, object]) -> None:
    """Refuse anything but the pinned binary, before creating state."""
    r = subprocess.run([binary, "--version"], capture_output=True, text=True)
    farmd = cast("dict[str, object]", pins["farmd"])
    want = [f"farmd {farmd['version']}", f"commit {farmd['commit']}"]
    if r.returncode != 0 or any(w not in r.stdout for w in want):
        raise SystemExit(
            f"refusing {binary}: --version said {r.stdout.strip()!r}, "
            f"the pin wants {' / '.join(want)}. An upgrade is a decision "
            f"with its own evidence; edit pins.json when it's made.")


def worker_config(name: str, runner: str, legs: list[str], farm: Path,
                  store: Path, pins: dict[str, object]) -> dict[str, object]:
    leg = cast("dict[str, object]", pins["leg"])
    worker = cast("dict[str, object]", pins["worker"])
    return {
        "state_dir": str(farm / "worker-state"),
        "slots": worker["slots"], "cpus": worker["cpus"],
        "memory_bytes": worker["memory_bytes"],
        "disk_bytes": worker["disk_bytes"], "labels": ["linux"],
        "veto_file": str(farm / "veto"), "allowed_submitters": ["me"],
        "poll_ms": 250, "renew_ms": 5000, "setup_timeout_secs": 600,
        "profiles": {name: {
            "argv": [runner] + legs, "classes": ["ci"],
            "network": leg["network"], "cpuset": leg["cpuset"],
            "executor": {"kind": "podman", "image": pins["image"],
                         "pids": leg["pids"],
                         "storage_root": str(store / "podman")}}}}


def run(cmd: list[str], timeout: float | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)


def must(cmd: list[str]) -> subprocess.CompletedProcess[str]:
    r = run(cmd)
    if r.returncode:
        raise SystemExit(f"FAILED {cmd}\n{r.stdout}\n{r.stderr}")
    return r


def main(argv: list[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv)
    legs: list[str] = []
    if "--" in raw:
        cut = raw.index("--")
        raw, legs = raw[:cut], raw[cut + 1:]
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("name")
    ap.add_argument("bundle")
    ap.add_argument("commit")
    ap.add_argument("tree")
    ap.add_argument("--runner", default="/usr/local/bin/cargo-focused")
    ap.add_argument("--farmd", default=str(Path.home() / ".local/bin/farmd"))
    ap.add_argument("--pins", type=Path, default=HERE / "pins.json")
    ap.add_argument("--work-root", type=Path,
                    default=Path.home() / ".aut/1/disposable-farm",
                    help="leg folders live here, one directory each")
    ap.add_argument("--store", type=Path, required=True,
                    help="operator-seeded Podman store holding the pinned image")
    a = ap.parse_args(raw)
    if not legs:
        ap.error("name the leg after --")
    pins = load_pins(a.pins)
    leg_pin = cast("dict[str, object]", pins["leg"])
    check_farmd(a.farmd, pins)

    work = a.work_root / a.name
    farm = work / "farm"
    os.environ["TMPDIR"] = str(work / "tmp")
    (work / "tmp").mkdir(parents=True, exist_ok=True)
    for key in list(os.environ):
        if key.startswith("KACHE_") or key in (
                "RUSTC_WRAPPER", "CARGO_TARGET_DIR", "CONTAINER_HOST"):
            del os.environ[key]
    if farm.exists():
        raise SystemExit(f"{farm} exists; a leg never reuses a farm")
    farm.mkdir(parents=True)
    procs: list[subprocess.Popen[str]] = []
    collected = False
    try:
        for ident, role in (("me", "submitter"), ("w1", "worker")):
            r = must([a.farmd, "token", "mint", "--state", str(farm / "state"),
                      "--id", ident, "--role", role])
            fd = os.open(farm / f"{ident}.token",
                         os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            os.write(fd, r.stdout.encode())
            os.close(fd)
        server_key = must([a.farmd, "identity", "--state",
                           str(farm / "state")]).stdout.strip()
        procs.append(subprocess.Popen(
            [a.farmd, "serve", "--state", str(farm / "state"),
             "--listen", "127.0.0.1:0", "--lease-ms", "30000"],
            stdout=(farm / "server.out").open("w"),
            stderr=(farm / "server.err").open("w"), text=True))
        for _ in range(200):
            if (farm / "server.out").stat().st_size:
                break
            time.sleep(0.05)
        addr = str(json.loads((farm / "server.out").read_text().splitlines()[0])
                   ["listening"])
        (farm / "worker.json").write_text(json.dumps(
            worker_config(a.name, a.runner, legs, farm, a.store, pins), indent=1))
        doc = run([a.farmd, "doctor", "--config", str(farm / "worker.json")],
                  timeout=180)
        (farm / "doctor.txt").write_text(doc.stdout + doc.stderr)
        print("doctor", doc.returncode, (doc.stdout + doc.stderr)[-500:], flush=True)
        if doc.returncode:
            raise SystemExit("doctor failed")
        procs.append(subprocess.Popen(
            [a.farmd, "worker", "--config", str(farm / "worker.json"),
             "--server", addr, "--server-key", server_key,
             "--token-file", str(farm / "w1.token")],
            stdout=(farm / "worker.err").open("w"),
            stderr=subprocess.STDOUT, text=True))
        client = ["--server", addr, "--server-key", server_key,
                  "--token-file", str(farm / "me.token")]
        for _ in range(200):
            if '"last_seen_ms"' in run([a.farmd, "queue", "--explain"] + client).stdout:
                break
            time.sleep(0.1)
        started = time.time()
        submit = [a.farmd, "submit", "--idempotency-key", f"disposable-{a.name}-1",
                  "--profile", a.name, "--label", a.name, "--class", "ci",
                  "--bundle", a.bundle, "--commit", a.commit, "--tree", a.tree,
                  "--cpus", str(leg_pin["cpus"]),
                  "--memory-bytes", str(leg_pin["memory_bytes"]),
                  "--disk-bytes", str(leg_pin["disk_bytes"]),
                  "--network", str(leg_pin["network"]),
                  "--timeout-secs", str(leg_pin["timeout_secs"]),
                  "--max-attempts", str(leg_pin["max_attempts"])]
        for output in cast("list[str]", leg_pin["outputs"]):
            submit += ["--output", output]
        r = run(submit + client, timeout=300)
        (work / "submit.json").write_text(r.stdout)
        print("submit", r.returncode, r.stdout[:1200], r.stderr, flush=True)
        if r.returncode:
            raise SystemExit("submit refused")
        job = str(json.loads(r.stdout)["job"]["id"])
        r = run([a.farmd, "wait", "--job", job, "--timeout-ms", "2400000"] + client,
                timeout=2460)
        (work / "wait.json").write_text(r.stdout)
        print("wait", r.returncode, r.stdout[:3000], flush=True)
        got = run([a.farmd, "collect", "--job", job, "--out",
                   str(work / "collect")] + client)
        print("collect", got.returncode, got.stdout, got.stderr)
        collected = got.returncode == 0
        print(f"total_ms={round((time.time() - started) * 1000)} "
              f"job={job} wait_rc={r.returncode}")
        return r.returncode
    finally:
        for p in reversed(procs):
            p.terminate()
        for p in reversed(procs):
            try:
                p.wait(timeout=15)
            except subprocess.TimeoutExpired:
                p.kill()
        print("disposable farm stopped")
        if collected:
            shutil.rmtree(farm)
            print("disposable farm state disposed; outputs and records kept")
        else:
            print(f"farm state kept for diagnosis at {farm}")


if __name__ == "__main__":
    raise SystemExit(main())
