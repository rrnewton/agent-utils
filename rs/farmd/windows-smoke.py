#!/usr/bin/env python3
"""Windows client smoke (#3105 farmd-tray-dashboard), run by CI.

A cross-build proves the client links and nothing more, so this runs
the real .exe on a Windows machine: help in its client-only reading,
named refusals for the server and worker it doesn't have, a tray state
from a fixture, the dashboard fixture over raw HTTP with its guards,
health against nothing (a red snapshot, exit 3), and the installer
applying, reporting, and applying again into a temp tree that stands
in for the profile and the Startup folder.

What it can't prove is the shell. A CI runner may have no interactive
Explorer, and even one that does can't click, so the bare tray gets
one bounded attempt whose outcome is reported either way: alive until
killed, or the named refusal. Nobody should read either as an icon
someone saw.

    rs/farmd/windows-smoke.py --farmd PATH/farmd.exe
"""

from __future__ import annotations

import argparse
import json
import pathlib
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse

FIXTURES = pathlib.Path(__file__).parent / "tests" / "fixtures"
failures: list[str] = []


def check(label: str, ok: bool, detail: str = "") -> None:
    print(f"{'ok  ' if ok else 'FAIL'} {label}" + (f" -- {detail}" if detail else ""))
    if not ok:
        failures.append(label)


def run(farmd: pathlib.Path, *args: str, timeout: float = 30) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(farmd), *args], capture_output=True, text=True, timeout=timeout
    )


def http(port: int, request: bytes) -> tuple[int, bytes]:
    with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
        s.sendall(request)
        s.shutdown(socket.SHUT_WR)
        chunks = []
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
    raw = b"".join(chunks)
    head, _, body = raw.partition(b"\r\n\r\n")
    status = int(head.split(b" ", 2)[1]) if head else 0
    return status, body


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--farmd", required=True, type=pathlib.Path)
    args = ap.parse_args()
    farmd = args.farmd.resolve()

    r = run(farmd, "--version")
    check("version", r.returncode == 0 and r.stdout.startswith("farmd "), r.stdout.strip())
    r = run(farmd, "--help")
    check("help is the client reading", r.returncode == 0 and "tray" in r.stdout
          and "no Windows worker" in r.stdout)
    for cmd in ("serve", "worker", "doctor", "token", "identity", "htcondor",
                "governor", "storage", "unit-templates", "accept-cache"):
        r = run(farmd, cmd)
        check(f"{cmd} refuses by name", r.returncode == 1
              and "windows-client-only:" in r.stderr, r.stderr.strip()[:160])
    r = run(farmd, "health", "--backend-config", "x.json")
    check("htcondor backend refuses", r.returncode == 1
          and "windows-client-only:" in r.stderr, r.stderr.strip()[:160])
    r = run(farmd, "health", "--config", "worker.json",
            "--server-key", "00" * 32, "--token-file", "t")
    check("worker config refuses", r.returncode == 1
          and "windows-client-only:" in r.stderr, r.stderr.strip()[:160])

    fixture = FIXTURES / "dashboard-busy.json"
    r = run(farmd, "tray", "--once", "--fixture", str(fixture))
    state = json.loads(r.stdout) if r.returncode == 0 else {}
    check("tray --once fixture", state.get("schema") == "farmd/tray/v1"
          and state.get("menu", [{}])[0].get("id") == "open-dashboard",
          json.dumps(state)[:200])
    r = run(farmd, "tray", "--stream", "--polls", "2", "--fixture", str(fixture))
    lines = [json.loads(x) for x in r.stdout.splitlines() if x.strip()]
    check("tray --stream fixture", len(lines) == 2
          and all(x["source"] == "fixture" for x in lines))

    with tempfile.TemporaryDirectory(prefix="farmd-windows-smoke-") as td:
        d = pathlib.Path(td)
        token = d / "admin.token"
        token.write_text("smoke-token-canary\n")
        # Health against nothing: a red snapshot is the contract, and
        # a unix: address keeps that shape instead of becoming usage.
        r = run(farmd, "health", "--server", "127.0.0.1:9",
                "--server-key", "00" * 32, "--token-file", str(token))
        snap = json.loads(r.stdout) if r.stdout.strip() else {}
        check("health unreachable is a snapshot", r.returncode == 3
              and snap.get("schema") == "farmd/health/v1"
              and snap.get("tray", {}).get("icon") == "down",
              f"rc={r.returncode} {r.stderr.strip()[:160]}")
        r = run(farmd, "health", "--server", "unix:/run/farmd.sock",
                "--server-key", "00" * 32, "--token-file", str(token))
        snap = json.loads(r.stdout) if r.stdout.strip() else {}
        check("health unix: is red, not usage", r.returncode == 3
              and snap.get("tray", {}).get("icon") == "down", f"rc={r.returncode}")

        dash = subprocess.Popen(
            [str(farmd), "dashboard", "--fixture", str(fixture),
             "--listen", "127.0.0.1:0"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            assert dash.stdout is not None
            line = dash.stdout.readline()
            url = json.loads(line)["dashboard"]
            parsed = urllib.parse.urlparse(url)
            port = parsed.port or 0
            bearer = urllib.parse.parse_qs(parsed.fragment)["token"][0]
            host = f"Host: 127.0.0.1:{port}\r\n".encode()
            status, body = http(port, b"GET / HTTP/1.1\r\n" + host + b"\r\n")
            check("dashboard shell", status == 200 and b"farmd" in body.lower())
            status, _ = http(port, b"GET /api/dashboard.json HTTP/1.1\r\n" + host + b"\r\n")
            check("dashboard data wants the token", status == 401, str(status))
            status, body = http(
                port, b"GET /api/dashboard.json HTTP/1.1\r\n" + host
                + f"Authorization: Bearer {bearer}\r\n\r\n".encode())
            doc = json.loads(body) if status == 200 else {}
            check("dashboard fixture json", doc.get("schema") == "farmd/dashboard/v1"
                  and doc.get("source") == "fixture")
            status, _ = http(port, b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
            check("dashboard host guard", status == 421, str(status))
        finally:
            dash.kill()

        # The installer into a tree standing in for the profile; the
        # Startup folder is just units_dir, as the caller supplies it.
        request = d / "request.json"
        req = {
            "schema": "farmd/install-request/v1",
            "prefix": str(d / "prefix"), "config_dir": str(d / "config"),
            "units_dir": str(d / "Startup"), "tray_autostart": True,
            "client": {"server": "127.0.0.1:7411", "server_key": "00" * 32,
                       "token_file": str(token), "backend_config": None,
                       "worker_config": None},
        }
        request.write_text(json.dumps(req))
        r = run(farmd, "install", "plan", "--request", str(request))
        plan = json.loads(r.stdout) if r.returncode == 0 else {}
        check("install plan", [a["kind"] for a in plan.get("actions", [])]
              == ["binary", "client-config", "tray-unit", "tray-enabled-link"],
              r.stderr.strip()[:200])
        r = run(farmd, "install", "apply", "--request", str(request))
        applied = json.loads(r.stdout) if r.returncode == 0 else {}
        exe = d / "prefix" / "bin" / "farmd.exe"
        launcher = d / "config" / "farmd-tray.cmd"
        stub = d / "Startup" / "farmd-tray.cmd"
        check("install apply", applied.get("changed") is True and exe.is_file()
              and launcher.is_file() and stub.is_file(), r.stderr.strip()[:200])
        check("installed exe is this build",
              exe.read_bytes() == farmd.read_bytes())
        text = launcher.read_text(encoding="utf-8")
        check("launcher starts the tray", "tray --client-config" in text
              and "--detach-console" in text and "smoke-token-canary" not in text,
              text.replace(chr(13), "")[:200])
        r = run(farmd, "install", "status", "--request", str(request))
        status = json.loads(r.stdout)["status"] if r.returncode == 0 else {}
        check("install status", status.get("tray_autostart", {}).get("state") == "enabled"
              and status.get("token_file_mode") is None
              and status.get("problems") == [], json.dumps(status)[:300])
        r = run(farmd, "install", "apply", "--request", str(request))
        again = json.loads(r.stdout) if r.returncode == 0 else {}
        check("install again changes nothing", again.get("changed") is False)
        # The installed copy runs from where the stub would start it.
        r = run(exe, "tray", "--once", "--client-config",
                str(d / "config" / "client.json"))
        state = json.loads(r.stdout) if r.returncode == 0 else {}
        check("installed tray --once is red, not broken",
              state.get("color") == "red", r.stderr.strip()[:200])
        req["tray_autostart"] = False
        request.write_text(json.dumps(req))
        r = run(farmd, "install", "apply", "--request", str(request))
        off = json.loads(r.stdout) if r.returncode == 0 else {}
        check("autostart off removes the pair",
              off.get("status", {}).get("tray_autostart", {}).get("state") == "disabled"
              and not launcher.exists() and not stub.exists())

    # The pump itself, bounded and reported rather than judged: a
    # runner without an interactive shell should refuse by name, and
    # one with a shell should keep the tray alive until we kill it.
    tray = subprocess.Popen(
        [str(farmd), "tray", "--fixture", str(fixture)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        rc = tray.wait(timeout=6)
        err = (tray.stderr.read() if tray.stderr else "").strip()
        print(f"note bare tray exited rc={rc}: {err[:300]}")
        check("bare tray refuses by name where there's no shell",
              rc == 1 and err.startswith("farmd: tray-"), err[:300])
    except subprocess.TimeoutExpired:
        print("note bare tray stayed alive for 6s (a shell took the icon, "
              "or the pump is waiting; no click was proven)")
        check("bare tray stays up", True)
        tray.kill()
        tray.wait(timeout=10)

    if failures:
        print(f"windows-smoke FAIL: {failures}", file=sys.stderr)
        return 1
    print("windows-smoke ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
