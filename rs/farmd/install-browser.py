#!/usr/bin/env python3
"""A browser meets the installer walkthrough (#3105).

Headless Chromium through Playwright against the real binary and a
disposable reference server: the page exchanges its single-use code,
draws the plan, takes the Install click, and has to reach done with
real health beside it. Screenshots assert their text before they
save, and the token never reaches the page, a filename, or a log.

    rs/farmd/install-browser.py --farmd rs/target/debug/farmd --out DIR

Not part of validation, as the dashboard screenshots aren't. Run it
on the farm or a quiet box, then actually open the pictures.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import subprocess
import sys
import tempfile
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from playwright.sync_api import ViewportSize


def run(farmd: pathlib.Path, *args: str) -> str:
    r = subprocess.run([str(farmd), *args], capture_output=True, text=True, timeout=60)
    if r.returncode != 0:
        raise SystemExit(f"farmd {args[0]} failed: {r.stderr.strip()}")
    return r.stdout.strip()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--farmd", required=True, type=pathlib.Path)
    ap.add_argument("--out", required=True, type=pathlib.Path)
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        print("install-browser: playwright isn't installed here", file=sys.stderr)
        return 2
    procs: list[subprocess.Popen[str]] = []
    try:
        with tempfile.TemporaryDirectory(prefix="farmd-install-browser-") as td:
            d = pathlib.Path(td)
            state = d / "server"
            key = run(args.farmd, "identity", "--state", str(state))
            cred = d / "cred"; cred.mkdir(); cred.chmod(0o700)
            token = cred / "worker.token"
            token.write_text(run(args.farmd, "token", "mint", "--state", str(state),
                                 "--id", "w1", "--role", "admin") + "\n")
            token.chmod(0o600)
            server = subprocess.Popen(
                [str(args.farmd), "serve", "--state", str(state), "--listen", "127.0.0.1:0"],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            procs.append(server)
            assert server.stdout is not None
            listening = json.loads(server.stdout.readline())["listening"]
            request = d / "request.json"
            request.write_text(json.dumps({
                "schema": "farmd/install-request/v1",
                "prefix": str(d / "prefix"), "config_dir": str(d / "config"),
                "units_dir": str(d / "units"), "tray_autostart": True,
                "client": {"server": listening, "server_key": key,
                           "token_file": str(token), "backend_config": None,
                           "worker_config": None},
            }))
            gui = subprocess.Popen(
                [str(args.farmd), "install", "gui", "--request", str(request),
                 "--listen", "127.0.0.1:0", "--no-open"],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            procs.append(gui)
            assert gui.stdout is not None
            gui.stdout.readline()  # the bare address, no credential
            url = json.loads(gui.stdout.readline())["installer_url"]
            failures: list[str] = []
            with sync_playwright() as pw:
                browser = pw.chromium.launch()
                page = browser.new_page(viewport={"width": 1280, "height": 900})
                viewports: tuple[tuple[str, ViewportSize], ...] = (
                    ("desktop", {"width": 1280, "height": 900}),
                    ("narrow", {"width": 390, "height": 844}))
                for label, viewport in viewports:
                    page.set_viewport_size(viewport)
                    errors: list[str] = []
                    page.on("console", lambda m: errors.append(m.text) if m.type == "error" else None)
                    if label == "desktop":
                        page.goto(url, wait_until="networkidle", timeout=15000)
                    page.wait_for_selector("#steps li", timeout=10000)
                    text = page.inner_text("main")
                    for said in ("Copy farmd binary", "Write the tray unit", "Test farm connection"):
                        if said not in text:
                            failures.append(f"{label}: plan lacks {said!r}")
                    if token.read_text().strip() in text:
                        failures.append(f"{label}: the token reached the page")
                    page.screenshot(path=str(args.out / f"install-planned-{label}.png"), full_page=True)
                    if label == "narrow":
                        page.set_viewport_size({"width": 1280, "height": 900})
                        page.click("#apply")
                        page.wait_for_function(
                            "() => document.getElementById('summary').textContent.includes('Installed')",
                            timeout=60000)
                        text = page.inner_text("main")
                        for said in ("done", "Farm health:"):
                            if said not in text:
                                failures.append(f"done: page lacks {said!r}: {text[:400]}")
                        page.screenshot(path=str(args.out / "install-done-desktop.png"), full_page=True)
                    if errors:
                        failures.append(f"{label}: console errors {errors}")
                browser.close()
            # The CLI agrees with what the page drew.
            status = json.loads(run(args.farmd, "install", "status", "--request", str(request)))
            if status["status"]["tray_autostart"]["state"] != "enabled":
                failures.append(f"status disagrees: {status['status']}")
            if failures:
                print("\n".join(failures), file=sys.stderr)
                return 1
            print(f"install-browser ok: {sorted(p.name for p in args.out.glob('*.png'))}")
            return 0
    finally:
        for p in procs:
            p.kill()


if __name__ == "__main__":
    raise SystemExit(main())
